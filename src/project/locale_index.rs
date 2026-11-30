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

    /// Build index by scanning a directory for locale JSON files.
    pub fn build_from_dir(dir: &Path) -> Self {
        let mut index = Self::new();

        let Ok(entries) = std::fs::read_dir(dir) else {
            return index;
        };

        for entry in entries.flatten() {
            let path = entry.path();
            if !is_locale_file(&path) {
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
}

fn is_locale_file(path: &Path) -> bool {
    if path.extension().and_then(|e| e.to_str()) != Some("json") {
        return false;
    }

    let path_str = path.to_string_lossy();

    // Check directory patterns
    if path_str.contains("/locales/")
        || path_str.contains("/translations/")
        || path_str.contains("/i18n/")
        || path_str.contains("/lang/")
        || path_str.contains("/messages/")
    {
        return true;
    }

    // Check filename patterns
    if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
        // 2-letter language code
        if stem.len() == 2 && stem.chars().all(|c| c.is_ascii_lowercase()) {
            return true;
        }
        // Language with region
        if (stem.len() == 5 || stem.len() == 6) && (stem.contains('-') || stem.contains('_')) {
            let parts: Vec<&str> = stem.split(['-', '_']).collect();
            if parts.len() == 2
                && parts[0].len() == 2
                && parts[0].chars().all(|c| c.is_ascii_lowercase())
            {
                return true;
            }
        }
    }

    false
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

    /// Writes each `(stem, json)` as `locales/<stem>.json` in a temp dir.
    fn locales_dir(files: &[(&str, &str)]) -> (tempfile::TempDir, PathBuf) {
        let root = tempfile::TempDir::new().unwrap();
        let dir = root.path().join("locales");
        std::fs::create_dir(&dir).unwrap();
        for (stem, json) in files {
            std::fs::write(dir.join(format!("{stem}.json")), json).unwrap();
        }
        (root, dir)
    }

    #[test]
    fn finds_missing_keys() {
        let (_root, dir) = locales_dir(&[
            ("en", r#"{"greeting": "Hello", "farewell": "Goodbye"}"#),
            ("fr", r#"{"greeting": "Bonjour"}"#),
        ]);
        let index = LocaleIndex::build_from_dir(&dir);

        let missing = index.get_missing_keys(&dir.join("fr.json"));
        assert_eq!(missing, vec!["farewell"]);

        // Base locale has no missing keys
        assert!(index.get_missing_keys(&dir.join("en.json")).is_empty());
    }

    #[test]
    fn prefers_en_as_base() {
        let (_root, dir) = locales_dir(&[
            ("fr", r#"{"a": "A"}"#),
            ("en", r#"{"a": "A", "b": "B"}"#),
            ("de", r#"{"a": "A"}"#),
        ]);
        let index = LocaleIndex::build_from_dir(&dir);

        // `b` is only in `en`, so `en` is the base.
        assert_eq!(index.get_missing_keys(&dir.join("fr.json")), vec!["b"]);
        assert_eq!(index.get_missing_keys(&dir.join("de.json")), vec!["b"]);
    }

    #[test]
    fn falls_back_to_alphabetical_base() {
        let (_root, dir) =
            locales_dir(&[("fr", r#"{"a": "A", "b": "B"}"#), ("de", r#"{"a": "A"}"#)]);
        let index = LocaleIndex::build_from_dir(&dir);

        // `de` sorts first, so it is the base.
        assert!(index.get_missing_keys(&dir.join("de.json")).is_empty());
        assert!(index.get_missing_keys(&dir.join("fr.json")).is_empty());
    }
}
