//! LocaleIndex — cross-file index for i18n translation keys.
//!
//! Groups JSON translation files by directory and extracts all keys,
//! enabling rules like `i18n-json-identical-keys` to compare keys
//! across locales.

use rustc_hash::{FxHashMap, FxHashSet};
use serde_json::Value;
use std::path::{Path, PathBuf};

/// Index of translation keys across locale files.
#[derive(Debug, Default)]
pub struct LocaleIndex {
    /// Map: directory -> locale_name -> set of keys
    /// e.g., "/app/locales" -> "en" -> {"greeting", "farewell", "errors.notFound"}
    dirs: FxHashMap<PathBuf, FxHashMap<String, FxHashSet<String>>>,
}

impl LocaleIndex {
    pub fn new() -> Self {
        Self::default()
    }

    /// Build index from a list of JSON file paths and their contents.
    pub fn build(files: &[(&Path, &str)]) -> Self {
        let mut index = Self::new();

        for (path, content) in files {
            if !is_locale_file(path, None) {
                continue;
            }

            let Some(dir) = path.parent() else { continue };
            let Some(locale_name) = path.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };

            let Ok(json) = serde_json::from_str::<Value>(content) else {
                continue;
            };

            let mut keys = FxHashSet::default();
            extract_keys(&json, &mut String::new(), &mut keys);

            index
                .dirs
                .entry(dir.to_path_buf())
                .or_default()
                .insert(locale_name.to_string(), keys);
        }

        index
    }

    /// Build index by scanning a directory for locale JSON files.
    /// `root` is the scan root, as for [`is_in_locale_dir`].
    pub fn build_from_dir(dir: &Path, root: Option<&Path>) -> Self {
        let mut index = Self::new();

        let Ok(entries) = std::fs::read_dir(dir) else {
            return index;
        };

        for entry in entries.flatten() {
            let path = entry.path();
            if !is_locale_file(&path, root) {
                continue;
            }

            let Some(locale_name) = path.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };

            let Ok(content) = std::fs::read_to_string(&path) else {
                continue;
            };

            let Ok(json) = serde_json::from_str::<Value>(&content) else {
                continue;
            };

            let mut keys = FxHashSet::default();
            extract_keys(&json, &mut String::new(), &mut keys);

            index
                .dirs
                .entry(dir.to_path_buf())
                .or_default()
                .insert(locale_name.to_string(), keys);
        }

        index
    }

    /// Ensure the directory containing `path` is indexed.
    pub fn ensure_indexed(&mut self, path: &Path) {
        let Some(dir) = path.parent() else { return };
        if self.dirs.contains_key(dir) {
            return;
        }
        let dir_index = Self::build_from_dir(dir, None);
        self.dirs.extend(dir_index.dirs);
    }

    /// Get all locales in the same directory as the given file.
    pub fn get_locales_in_dir(&self, path: &Path) -> Option<&FxHashMap<String, FxHashSet<String>>> {
        let dir = path.parent()?;
        self.dirs.get(dir)
    }

    /// Get keys for a specific locale file.
    pub fn get_keys(&self, path: &Path) -> Option<&FxHashSet<String>> {
        let dir = path.parent()?;
        let locale = path.file_stem()?.to_str()?;
        self.dirs.get(dir)?.get(locale)
    }

    /// Find the base locale (en, or first alphabetically).
    pub fn get_base_locale(&self, path: &Path) -> Option<&str> {
        let locales = self.get_locales_in_dir(path)?;
        // Prefer "en" as base
        if locales.contains_key("en") {
            return Some("en");
        }
        // Fall back to first alphabetically
        locales.keys().map(|s| s.as_str()).min()
    }

    /// Get missing keys: keys in base locale but not in target locale.
    pub fn get_missing_keys(&self, path: &Path) -> Vec<String> {
        let Some(dir) = path.parent() else {
            return vec![];
        };
        let Some(locale) = path.file_stem().and_then(|s| s.to_str()) else {
            return vec![];
        };
        let Some(locales) = self.dirs.get(dir) else {
            return vec![];
        };

        // Find base locale
        let base = if locales.contains_key("en") {
            "en"
        } else {
            match locales.keys().map(|s| s.as_str()).min() {
                Some(b) => b,
                None => return vec![],
            }
        };

        // If this is the base locale, nothing is missing
        if locale == base {
            return vec![];
        }

        let Some(base_keys) = locales.get(base) else {
            return vec![];
        };
        let Some(target_keys) = locales.get(locale) else {
            return vec![];
        };

        let mut missing: Vec<String> = base_keys.difference(target_keys).cloned().collect();
        missing.sort();
        missing
    }

    /// Get extra keys: keys in target locale but not in base locale.
    pub fn get_extra_keys(&self, path: &Path) -> Vec<String> {
        let Some(dir) = path.parent() else {
            return vec![];
        };
        let Some(locale) = path.file_stem().and_then(|s| s.to_str()) else {
            return vec![];
        };
        let Some(locales) = self.dirs.get(dir) else {
            return vec![];
        };

        let base = if locales.contains_key("en") {
            "en"
        } else {
            match locales.keys().map(|s| s.as_str()).min() {
                Some(b) => b,
                None => return vec![],
            }
        };

        if locale == base {
            return vec![];
        }

        let Some(base_keys) = locales.get(base) else {
            return vec![];
        };
        let Some(target_keys) = locales.get(locale) else {
            return vec![];
        };

        let mut extra: Vec<String> = target_keys.difference(base_keys).cloned().collect();
        extra.sort();
        extra
    }

    pub fn is_empty(&self) -> bool {
        self.dirs.is_empty()
    }
}

/// Directories that hold translation files.
const LOCALE_DIRS: &[&str] = &[
    "/locale/",
    "/locales/",
    "/translations/",
    "/i18n/",
    "/lang/",
    "/langs/",
    "/messages/",
];

/// True when `path` sits under a translation directory.
/// Only the part below the scan `root` counts.
pub(crate) fn is_in_locale_dir(path: &Path, root: Option<&Path>) -> bool {
    let path_str = crate::rules::path_utils::path_for_matching(path, root);
    LOCALE_DIRS.iter().any(|dir| path_str.contains(dir))
}

/// True when `path` is a JSON translation file.
/// Found by its directory or its locale name (`fr-FR.json`).
pub(crate) fn is_locale_file(path: &Path, root: Option<&Path>) -> bool {
    if path.extension().and_then(|e| e.to_str()) != Some("json") {
        return false;
    }

    is_in_locale_dir(path, root)
        || path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .is_some_and(is_locale_stem)
}

/// True when `stem` is a BCP 47 locale tag.
/// A language, then an optional script and region: `zh-Hans-CN`.
/// A three-letter language needs an uppercase region: `fil-PH`.
pub(crate) fn is_locale_stem(stem: &str) -> bool {
    let mut subtags = stem.split(['-', '_']).peekable();
    let language = subtags.next().unwrap_or_default();
    subtags.next_if(|subtag| is_script_subtag(subtag));
    let region = subtags.next_if(|subtag| is_region_subtag(subtag));
    if subtags.next().is_some() || !language.bytes().all(|b| b.is_ascii_lowercase()) {
        return false;
    }
    match language.len() {
        2 => true,
        3 => region.is_some_and(|region| region.bytes().all(|b| b.is_ascii_uppercase())),
        _ => false,
    }
}

/// An ISO 15924 script, title-cased as BCP 47 writes it: `Hans`.
/// A lowercase word such as `kits` names none.
fn is_script_subtag(subtag: &str) -> bool {
    let mut letters = subtag.bytes();
    subtag.len() == 4
        && letters.next().is_some_and(|b| b.is_ascii_uppercase())
        && letters.all(|b| b.is_ascii_lowercase())
}

/// An ISO 3166 region (`GB`, `gb`) or a UN M.49 one (`419`).
fn is_region_subtag(subtag: &str) -> bool {
    let is_letters = subtag.len() == 2 && subtag.bytes().all(|b| b.is_ascii_alphabetic());
    let is_digits = subtag.len() == 3 && subtag.bytes().all(|b| b.is_ascii_digit());
    is_letters || is_digits
}

fn extract_keys(value: &Value, prefix: &mut String, keys: &mut FxHashSet<String>) {
    match value {
        Value::Object(map) => {
            for (key, val) in map {
                let was_empty = prefix.is_empty();
                if !was_empty {
                    prefix.push('.');
                }
                prefix.push_str(key);

                if val.is_string() {
                    keys.insert(prefix.clone());
                } else {
                    extract_keys(val, prefix, keys);
                }

                // Restore prefix
                if was_empty {
                    prefix.clear();
                } else {
                    // Remove ".key"
                    let dot_pos = prefix.rfind('.').unwrap_or(0);
                    prefix.truncate(dot_pos);
                }
            }
        }
        Value::String(_) => {
            // Already handled by parent
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A case: its name, its path, its verdict.
    const LOCALE_FILE_CASES: &[(&str, &str, bool)] = &[
        ("two-letter code", "fr.json", true),
        ("language and region", "config/fr-FR.json", true),
        ("underscore region", "config/pt_BR.json", true),
        ("numeric region", "config/es-419.json", true),
        ("lowercase region", "config/en-gb.json", true),
        ("language and script", "config/sr-Latn.json", true),
        ("underscore script", "config/zh_Hant.json", true),
        ("script and region", "config/zh-Hans-CN.json", true),
        ("Filipino", "config/fil-PH.json", true),
        ("Filipino under locale/", "locale/fil-PH.json", true),
        ("Cantonese under l10n/", "l10n/yue-HK.json", true),
        ("Hawaiian under intl/", "intl/haw-US.json", true),
        ("Asturian at the root", "ast-ES.json", true),
        ("Central Kurdish", "config/ckb-IQ.json", true),
        ("any name in a locale dir", "locales/common.json", true),
        ("any name under locale/", "locale/common.json", true),
        ("any name under langs/", "langs/common.json", true),
        ("a word after a language code", "config/my-app.json", false),
        ("not a language code", "config/db-cfg.json", false),
        ("a lowercase four-letter word", "config/ui-kits.json", false),
        ("three letters, lowercase tail", "config/foo-ba.json", false),
        ("version suffix", "config/api_v1.json", false),
        ("three parts", "config/a-b-c.json", false),
        ("plain config", "config/settings.json", false),
        ("a locale name, not JSON", "locale/fil-PH.yaml", false),
    ];

    /// The i18n rules that read only locale files.
    const LOCALE_FILE_RULES: &[&str] = &[
        "i18n-json-no-empty-values",
        "i18n-json-no-nesting",
        "i18n-json-valid-message-syntax",
        "i18n-json-no-untranslated",
        "i18n-json-identical-keys",
        "i18n-json-identical-placeholders",
    ];

    #[test]
    fn the_i18n_rules_agree_on_what_a_locale_file_is() {
        // Next to `en.json`, each rule flags a locale file.
        let base = r#"{"same": "Hello there", "only_base": "Base only", "greet": "Hi {name} you"}"#;
        let file = r#"{"same": "Hello there", "greet": "Salut tout", "empty": "", "nested": {"k": "v"}, "bad": "Hello {name"}"#;
        for &(case, rel, expected) in LOCALE_FILE_CASES {
            let dir = tempfile::TempDir::new().unwrap();
            let path = dir.path().join(rel);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path.with_file_name("en.json"), base).unwrap();
            std::fs::write(&path, file).unwrap();
            let root = Some(dir.path());
            assert_eq!(is_locale_file(&path, root), expected, "{case}: {rel}");
            let project = crate::project::ProjectCtx {
                project_root: root.map(Path::to_path_buf),
                ..crate::project::ProjectCtx::default()
            };
            let ctx = crate::rules::backend::CheckCtx::for_test_with_project(&path, file, &project);
            for id in LOCALE_FILE_RULES {
                let rule = crate::rules::all_rule_defs_static()
                    .iter()
                    .find(|rule| rule.meta.id == *id)
                    .unwrap();
                let flagged = rule.backends.iter().any(|(_, backend)| match backend {
                    crate::rules::backend::Backend::Text(check) => {
                        !crate::rules::test_helpers::run_text_check(check.as_ref(), &ctx).is_empty()
                    }
                    _ => false,
                });
                assert_eq!(flagged, expected, "{case}: {rel}, {id}");
            }
        }
    }

    // A repo cloned under `locales/` indexes only its own `locales/`.
    #[test]
    fn build_from_dir_reads_dirs_below_the_root() {
        let clone = tempfile::TempDir::new().unwrap();
        let root = clone.path().join("locales/depot");
        for rel in ["config/settings.json", "locales/common.json"] {
            let path = root.join(rel);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, r#"{"a": "b"}"#).unwrap();
        }
        let index = |dir: &str| LocaleIndex::build_from_dir(&root.join(dir), Some(&root));
        assert!(index("config").is_empty(), "the clone's dirs count");
        assert!(!index("locales").is_empty());
    }

    #[test]
    fn extracts_flat_keys() {
        let json = r#"{"greeting": "Hello", "farewell": "Goodbye"}"#;
        let val: Value = serde_json::from_str(json).unwrap();
        let mut keys = FxHashSet::default();
        extract_keys(&val, &mut String::new(), &mut keys);
        assert!(keys.contains("greeting"));
        assert!(keys.contains("farewell"));
        assert_eq!(keys.len(), 2);
    }

    #[test]
    fn extracts_nested_keys() {
        let json = r#"{"errors": {"notFound": "Not found", "forbidden": "Forbidden"}}"#;
        let val: Value = serde_json::from_str(json).unwrap();
        let mut keys = FxHashSet::default();
        extract_keys(&val, &mut String::new(), &mut keys);
        assert!(keys.contains("errors.notFound"));
        assert!(keys.contains("errors.forbidden"));
        assert_eq!(keys.len(), 2);
    }

    #[test]
    fn builds_index_from_files() {
        let files: Vec<(&Path, &str)> = vec![
            (
                Path::new("/app/locales/en.json"),
                r#"{"greeting": "Hello", "farewell": "Goodbye"}"#,
            ),
            (
                Path::new("/app/locales/fr.json"),
                r#"{"greeting": "Bonjour"}"#,
            ),
        ];
        let index = LocaleIndex::build(&files);
        assert!(!index.is_empty());

        let en_keys = index.get_keys(Path::new("/app/locales/en.json")).unwrap();
        assert!(en_keys.contains("greeting"));
        assert!(en_keys.contains("farewell"));

        let fr_keys = index.get_keys(Path::new("/app/locales/fr.json")).unwrap();
        assert!(fr_keys.contains("greeting"));
        assert!(!fr_keys.contains("farewell"));
    }

    #[test]
    fn finds_missing_keys() {
        let files: Vec<(&Path, &str)> = vec![
            (
                Path::new("/app/locales/en.json"),
                r#"{"greeting": "Hello", "farewell": "Goodbye"}"#,
            ),
            (
                Path::new("/app/locales/fr.json"),
                r#"{"greeting": "Bonjour"}"#,
            ),
        ];
        let index = LocaleIndex::build(&files);

        let missing = index.get_missing_keys(Path::new("/app/locales/fr.json"));
        assert_eq!(missing, vec!["farewell"]);

        // Base locale has no missing keys
        let missing_en = index.get_missing_keys(Path::new("/app/locales/en.json"));
        assert!(missing_en.is_empty());
    }

    #[test]
    fn finds_extra_keys() {
        let files: Vec<(&Path, &str)> = vec![
            (
                Path::new("/app/locales/en.json"),
                r#"{"greeting": "Hello"}"#,
            ),
            (
                Path::new("/app/locales/fr.json"),
                r#"{"greeting": "Bonjour", "extra": "Extra"}"#,
            ),
        ];
        let index = LocaleIndex::build(&files);

        let extra = index.get_extra_keys(Path::new("/app/locales/fr.json"));
        assert_eq!(extra, vec!["extra"]);
    }

    #[test]
    fn prefers_en_as_base() {
        let files: Vec<(&Path, &str)> = vec![
            (Path::new("/app/locales/fr.json"), r#"{"a": "A"}"#),
            (Path::new("/app/locales/en.json"), r#"{"a": "A", "b": "B"}"#),
            (Path::new("/app/locales/de.json"), r#"{"a": "A"}"#),
        ];
        let index = LocaleIndex::build(&files);

        assert_eq!(
            index.get_base_locale(Path::new("/app/locales/fr.json")),
            Some("en")
        );
    }

    #[test]
    fn falls_back_to_alphabetical_base() {
        let files: Vec<(&Path, &str)> = vec![
            (Path::new("/app/locales/fr.json"), r#"{"a": "A", "b": "B"}"#),
            (Path::new("/app/locales/de.json"), r#"{"a": "A"}"#),
        ];
        let index = LocaleIndex::build(&files);

        // "de" comes before "fr" alphabetically
        assert_eq!(
            index.get_base_locale(Path::new("/app/locales/fr.json")),
            Some("de")
        );
    }

    // `--staged` lists a root `locales/` file without `./`.
    #[test]
    fn root_locales_dir_holds_locale_files() {
        assert!(is_in_locale_dir(Path::new("locales/common.json"), None));
        assert!(is_locale_file(Path::new("locales/common.json"), None));
    }

    // A partial `locales` match is not a locale directory.
    #[test]
    fn dir_near_a_locales_substring_holds_no_locale_file() {
        assert!(!is_in_locale_dir(Path::new("mylocales/common.json"), None));
        assert!(!is_locale_file(Path::new("mylocales/common.json"), None));
    }

    // Neither scan mode nor clone location changes the verdict.
    #[test]
    fn locale_files_ignore_the_spelling_and_the_root() {
        crate::rules::path_utils::assert_same_verdict_for_any_spelling(|path, root| {
            (is_in_locale_dir(path, root), is_locale_file(path, root))
        });
    }
}
