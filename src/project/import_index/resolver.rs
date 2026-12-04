//! Resolves a file's imports to indexed files.
//! The index keeps it to read other texts later.
//! `--diff-only` reads base revisions with it.

use rustc_hash::FxHashSet;
use std::path::{Path, PathBuf};
use tree_sitter::Parser;

use super::{
    FileExtract, ImportKind, ImportedSymbol, OxcPathResolver, RustModuleGraph, extract_text,
    is_indexable, resolve_glob_import_targets, resolve_specifier,
};
use crate::files::{Language, SourceFile};

/// The resolvers `build` makes, kept with the index.
#[derive(Debug, Default)]
pub(super) struct ImportResolver {
    /// Every indexed file, canonical.
    known_paths: FxHashSet<PathBuf>,
    /// TypeScript paths, aliases and packages.
    paths: OxcPathResolver,
    /// Rust modules, from their `mod` declarations.
    pub(super) rust: RustModuleGraph,
}

impl ImportResolver {
    pub(super) fn new(
        known_paths: FxHashSet<PathBuf>,
        paths: OxcPathResolver,
        rust: RustModuleGraph,
    ) -> Self {
        Self {
            known_paths,
            paths,
            rust,
        }
    }

    /// The indexed file a TypeScript `specifier` names.
    pub(super) fn specifier(&self, importer: &Path, specifier: &str) -> Option<PathBuf> {
        resolve_specifier(importer, specifier, &self.known_paths, &self.paths)
    }

    /// Resolves each import of `extract`, the file at `path`.
    /// A glob adds one namespace import per matching file.
    pub(super) fn resolve(&self, path: &Path, extract: &mut FileExtract) {
        let is_rust = matches!(path.extension().and_then(|e| e.to_str()), Some("rs"));
        // An import that does not resolve keeps its target.
        for imp in &mut extract.imports {
            let resolved = if is_rust {
                self.rust.resolve(path, &imp.specifier)
            } else {
                self.specifier(path, &imp.specifier)
            };
            if resolved.is_some() {
                imp.source_path = resolved;
            }
        }
        if is_rust {
            return;
        }
        // Vite loads each matching module whole, like `import * as ns`.
        // A lazy glob (the default) loads them later, like `import()`.
        let glob_edges: Vec<ImportedSymbol> = extract
            .glob_imports
            .iter()
            .flat_map(|glob| {
                resolve_glob_import_targets(path, &glob.pattern, &self.known_paths, &self.paths)
                    .into_iter()
                    .map(move |target| ImportedSymbol {
                        local_name: String::new(),
                        imported_name: "*".into(),
                        kind: ImportKind::Namespace,
                        specifier: glob.pattern.clone(),
                        source_path: Some(target),
                        line: glob.line,
                        is_type_only: false,
                        is_runtime_value: true,
                        is_dynamic: !glob.is_eager,
                    })
            })
            .collect();
        extract.imports.extend(glob_edges);
    }

    /// Resolves the imports of `text`, as the file at `path`.
    /// Empty for a language the index does not read.
    pub(super) fn imports_of(&self, path: &Path, text: &str) -> Vec<ImportedSymbol> {
        let Some(language) = Language::from_path(path).filter(|lang| is_indexable(*lang)) else {
            return Vec::new();
        };
        let file = SourceFile {
            path: path.to_path_buf(),
            language,
        };
        let Some((canonical, mut extract)) =
            extract_text(&mut Parser::new(), &file, text.to_owned())
        else {
            return Vec::new();
        };
        self.resolve(&canonical, &mut extract);
        extract.imports
    }
}

#[cfg(test)]
mod tests {
    use super::super::ImportIndex;
    use super::*;

    /// Writes `files` in a new directory, then indexes them.
    fn index_of(files: &[(&str, &str)]) -> (tempfile::TempDir, PathBuf, ImportIndex) {
        let dir = tempfile::TempDir::new().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let sources: Vec<SourceFile> = files
            .iter()
            .map(|(name, text)| {
                let path = root.join(name);
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(&path, text).unwrap();
                let language = Language::from_path(&path).unwrap();
                SourceFile { path, language }
            })
            .collect();
        let index = ImportIndex::build(&sources.iter().collect::<Vec<_>>());
        (dir, root, index)
    }

    /// The targets `text` imports, read as the file at `name`.
    fn targets(index: &ImportIndex, root: &Path, name: &str, text: &str) -> Vec<PathBuf> {
        let imports = index.imports_of(&root.join(name), text);
        imports.into_iter().filter_map(|i| i.source_path).collect()
    }

    #[test]
    fn a_text_resolves_like_the_file_it_stands_for() {
        let (_dir, root, index) = index_of(&[
            ("hub.ts", "export const x = 1;\n"),
            ("a.ts", "export const a = 1;\n"),
            ("src/lib.rs", "mod m;\n"),
            ("src/m.rs", "pub fn f() {}\n"),
        ]);
        let hub = root.join("hub.ts");
        let text = "import { x } from './hub';\n";
        assert_eq!(targets(&index, &root, "a.ts", text), [hub.clone()]);
        // A deleted file's base text resolves too.
        assert_eq!(targets(&index, &root, "gone.ts", text), [hub]);
        let rust = "mod m;\nuse crate::m::f;\n";
        let m = root.join("src/m.rs");
        assert_eq!(targets(&index, &root, "src/lib.rs", rust), [m]);
        assert!(targets(&index, &root, "data.json", text).is_empty());
    }
}
