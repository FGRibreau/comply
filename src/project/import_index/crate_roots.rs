//! Crate roots, and the directory a `mod` resolves in.

use std::path::{Path, PathBuf};

/// The directory where `parent_file`'s `mod foo;` finds `foo`.
/// A crate root or `mod.rs` looks in its own directory.
/// Any other module file looks in `<dir>/<stem>/`.
pub(super) fn rust_child_search_dir(parent_file: &Path) -> PathBuf {
    let parent_dir = parent_file.parent().unwrap_or(Path::new(""));
    let is_mod_rs = parent_file.file_name().is_some_and(|n| n == "mod.rs");
    if is_mod_rs || is_conventional_rust_crate_root(parent_file) {
        return parent_dir.to_path_buf();
    }
    let stem = parent_file.file_stem().unwrap_or_default();
    parent_dir.join(stem)
}

/// Any `lib.rs`, `main.rs` or packaged `build.rs` is a crate root.
/// So is a child of `src/bin/`, `tests/`, `benches/`, `examples/`.
/// A `[[bin]] path` elsewhere leaves its `mod`s unresolved.
pub(crate) fn is_conventional_rust_crate_root(path: &Path) -> bool {
    let Some(dir) = path.parent() else {
        return false;
    };
    let has_manifest = |d: &Path| d.join("Cargo.toml").is_file();
    match path.file_name().and_then(|n| n.to_str()) {
        Some("lib.rs" | "main.rs") => return true,
        Some("build.rs") => return has_manifest(dir),
        _ => {}
    }
    match dir.file_name().and_then(|n| n.to_str()) {
        Some("tests" | "benches" | "examples") => dir.parent().is_some_and(has_manifest),
        Some("bin") => dir
            .parent()
            .filter(|src| src.file_name().is_some_and(|n| n == "src"))
            .and_then(Path::parent)
            .is_some_and(has_manifest),
        _ => false,
    }
}
