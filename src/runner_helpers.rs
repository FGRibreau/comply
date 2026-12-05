//! Shared helpers for the external-tool subprocess runners.
//!
//! Every runner (clippy, cargo-shear, …) needs a binary probe ("is this CLI
//! tool installed?") and the cargo workspace root of a source file.
//!
//! Before this module existed each runner reimplemented all three.
//! Five runners × ~36 lines each was the dominant clone-detection
//! signal in `comply` itself, plus a real Rule of Three violation.
//!
//! The runners still own their availability `OnceLock` because each
//! tool needs its own cached probe — but the BODY of that probe is
//! now `runner_helpers::probe_binary("cargo", &["shear", "--version"])`,
//! which is one line.

use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::Result;
use rustc_hash::FxHashSet;

use crate::files::{Language, SourceFile};
use crate::project::ImportIndex;

/// True if running `<cmd> <args...>` succeeds. Used by every runner's
/// `is_available()` to test for the presence of the underlying CLI tool.
/// Errors (binary not on PATH, exec failure) all collapse to `false`.
#[must_use]
pub fn probe_binary(cmd: &str, args: &[&str]) -> bool {
    Command::new(cmd)
        .args(args)
        .output()
        .is_ok_and(|out| out.status.success())
}

/// Walk parents of `path` to the root of the *cargo workspace* it
/// belongs to: the nearest ancestor `Cargo.toml` that declares a
/// `[workspace]` table. Falls back to the nearest ancestor `Cargo.toml`
/// (a standalone crate) when none declares a workspace. Returns the
/// directory, not the manifest path.
///
/// The first `Cargo.toml` of a workspace member is the member's own —
/// grouping by it makes a runner compile each member separately instead of
/// once per workspace. Resolving to the workspace root lets one `cargo`
/// invocation cover every member with a shared build.
///
/// Detection is a textual `[workspace]` probe, so it does not honor
/// `workspace.exclude`: a file under an excluded member is still
/// attributed to the parent workspace.
///
/// Pick this resolver for runners that accept `--workspace` and benefit
/// from a shared build (clippy lint, cargo-shear).
#[must_use]
pub fn find_cargo_workspace_root(path: &Path) -> Option<PathBuf> {
    let canonical = path.canonicalize().ok()?;
    let mut current = canonical.parent();
    let mut nearest = None;
    while let Some(dir) = current {
        let cargo_toml = dir.join("Cargo.toml");
        if cargo_toml.is_file() {
            if nearest.is_none() {
                nearest = Some(dir.to_path_buf());
            }
            if std::fs::read_to_string(&cargo_toml)
                .is_ok_and(|content| content.contains("[workspace]"))
            {
                return Some(dir.to_path_buf());
            }
        }
        current = dir.parent();
    }
    nearest
}

/// Each cargo workspace `file` builds in, with its package's file.
/// A file with no `Cargo.toml` above builds in its includers.
/// `index` finds them, up any chain of such files.
#[must_use]
pub fn cargo_homes(file: &Path, index: &ImportIndex) -> Vec<(PathBuf, PathBuf)> {
    if let Some(root) = find_cargo_workspace_root(file) {
        return vec![(root, file.to_path_buf())];
    }
    let Ok(start) = file.canonicalize() else {
        return Vec::new();
    };
    let mut homes = Vec::new();
    let mut seen = FxHashSet::default();
    let mut loose = vec![start];
    while let Some(current) = loose.pop() {
        for includer in index.rust_includers(&current) {
            if !seen.insert(includer.to_path_buf()) {
                continue;
            }
            match find_cargo_workspace_root(includer) {
                Some(root) => homes.push((root, includer.to_path_buf())),
                None => loose.push(includer.to_path_buf()),
            }
        }
    }
    homes
}

/// The Rust `mod` graph of the whole project around `rs_files`.
/// [`cargo_homes`] reads loose files' includers from it.
/// Empty when every file has a `Cargo.toml` above it.
pub fn includers_index(rs_files: &[&SourceFile]) -> Result<ImportIndex> {
    let Some(loose) = rs_files
        .iter()
        .find(|f| find_cargo_workspace_root(&f.path).is_none())
    else {
        return Ok(ImportIndex::default());
    };
    let project = crate::files::project_files(Some(loose))?;
    let rust: Vec<&SourceFile> = project
        .iter()
        .filter(|f| f.language == Language::Rust)
        .collect();
    Ok(ImportIndex::build(&rust))
}

/// Cargo's package selection for a clippy run in `workspace`.
/// Each anchor adds `-p <name>` for the package owning it.
/// Falls back to `--workspace` when an anchor has no package.
#[must_use]
pub fn cargo_package_args(workspace: &Path, anchors: &[&Path]) -> Vec<String> {
    let names: Option<std::collections::BTreeSet<String>> = anchors
        .iter()
        .map(|anchor| owning_package(workspace, anchor))
        .collect();
    match names {
        Some(names) if !names.is_empty() => names
            .into_iter()
            .flat_map(|name| ["-p".to_owned(), name])
            .collect(),
        _ => vec!["--workspace".to_owned()],
    }
}

/// Name of the nearest `[package]` manifest above `file`, searched up to
/// `workspace` (canonical) inclusive.
fn owning_package(workspace: &Path, file: &Path) -> Option<String> {
    let canonical = file.canonicalize().ok()?;
    canonical
        .ancestors()
        .skip(1)
        .take_while(|dir| dir.starts_with(workspace))
        .find_map(|dir| {
            let manifest: toml::Value = std::fs::read_to_string(dir.join("Cargo.toml"))
                .ok()?
                .parse()
                .ok()?;
            Some(manifest.get("package")?.get("name")?.as_str()?.to_owned())
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn probe_unknown_binary_returns_false() {
        assert!(!probe_binary(
            "definitely-not-a-real-binary-xyz",
            &["--version"]
        ));
    }

    #[test]
    fn workspace_root_resolves_member_to_root_with_workspace_table() {
        let tmp = tempfile::TempDir::new().unwrap();
        let root = tmp.path();
        std::fs::write(
            root.join("Cargo.toml"),
            "[workspace]\nmembers = [\"member\"]\n",
        )
        .unwrap();
        let member_src = root.join("member").join("src");
        std::fs::create_dir_all(&member_src).unwrap();
        std::fs::write(
            root.join("member").join("Cargo.toml"),
            "[package]\nname = \"member\"\n",
        )
        .unwrap();
        let file = member_src.join("lib.rs");
        std::fs::write(&file, "").unwrap();

        // Resolves to the workspace root, NOT the member manifest, so one
        // clippy run covers every member.
        assert_eq!(
            find_cargo_workspace_root(&file),
            Some(std::fs::canonicalize(root).unwrap())
        );
    }

    #[test]
    fn workspace_root_is_none_when_no_ancestor_manifest() {
        let tmp = tempfile::TempDir::new().unwrap();
        let file = tmp.path().join("loose.rs");
        std::fs::write(&file, "").unwrap();
        // No Cargo.toml in this branch (TempDir lives under the system temp
        // dir, which has no manifest) → neither a workspace nor a crate.
        assert_eq!(find_cargo_workspace_root(&file), None);
    }

    #[test]
    fn workspace_root_is_noop_for_standalone_crate() {
        let tmp = tempfile::TempDir::new().unwrap();
        let root = tmp.path();
        std::fs::write(root.join("Cargo.toml"), "[package]\nname = \"solo\"\n").unwrap();
        let src = root.join("src");
        std::fs::create_dir_all(&src).unwrap();
        let file = src.join("main.rs");
        std::fs::write(&file, "").unwrap();

        // No `[workspace]` anywhere: falls back to the crate's own dir,
        // matching the previous nearest-Cargo.toml behavior.
        assert_eq!(
            find_cargo_workspace_root(&file),
            Some(std::fs::canonicalize(root).unwrap())
        );
    }

    /// Writes `files` (path, content) under a fresh temp dir.
    fn fixture(files: &[(&str, &str)]) -> tempfile::TempDir {
        let tmp = tempfile::TempDir::new().unwrap();
        for (path, content) in files {
            let full = tmp.path().join(path);
            std::fs::create_dir_all(full.parent().unwrap()).unwrap();
            std::fs::write(full, content).unwrap();
        }
        tmp
    }

    fn package_args_for(tmp: &tempfile::TempDir, paths: &[&str]) -> Vec<String> {
        let anchors: Vec<PathBuf> = paths.iter().map(|p| tmp.path().join(p)).collect();
        let refs: Vec<&Path> = anchors.iter().map(PathBuf::as_path).collect();
        let root = find_cargo_workspace_root(refs[0]).unwrap();
        cargo_package_args(&root, &refs)
    }

    #[test]
    fn package_args_select_only_the_members_owning_the_files() {
        let tmp = fixture(&[
            ("Cargo.toml", "[workspace]\nmembers = [\"a\", \"b\"]\n"),
            ("a/Cargo.toml", "[package]\nname = \"a\"\n"),
            ("a/src/lib.rs", ""),
            ("a/tests/it.rs", ""),
            ("b/Cargo.toml", "[package]\nname = \"b\"\n"),
            ("b/src/lib.rs", ""),
        ]);
        assert_eq!(
            package_args_for(&tmp, &["a/src/lib.rs", "a/tests/it.rs"]),
            ["-p", "a"]
        );
        assert_eq!(
            package_args_for(&tmp, &["b/src/lib.rs", "a/src/lib.rs"]),
            ["-p", "a", "-p", "b"]
        );
    }

    #[test]
    fn package_args_select_a_root_package() {
        let tmp = fixture(&[
            (
                "Cargo.toml",
                "[workspace]\nmembers = [\"a\"]\n\n[package]\nname = \"root\"\n",
            ),
            ("src/main.rs", ""),
            ("a/Cargo.toml", "[package]\nname = \"a\"\n"),
        ]);
        assert_eq!(package_args_for(&tmp, &["src/main.rs"]), ["-p", "root"]);
    }

    #[test]
    fn package_args_fall_back_to_workspace_for_a_file_outside_any_package() {
        let tmp = fixture(&[
            ("Cargo.toml", "[workspace]\nmembers = [\"a\"]\n"),
            ("a/Cargo.toml", "[package]\nname = \"a\"\n"),
            ("a/src/lib.rs", ""),
            ("scripts/loose.rs", ""),
        ]);
        assert_eq!(
            package_args_for(&tmp, &["a/src/lib.rs", "scripts/loose.rs"]),
            ["--workspace"]
        );
    }

    /// The sorted cargo homes of `file`, with `files` indexed.
    fn homes_of(
        project: &tempfile::TempDir,
        files: &[(&str, &str)],
        file: &str,
    ) -> Vec<(PathBuf, PathBuf)> {
        let sources: Vec<SourceFile> = files
            .iter()
            .filter(|(path, _)| path.ends_with(".rs"))
            .map(|(path, _)| SourceFile {
                path: project.path().join(path),
                language: Language::Rust,
            })
            .collect();
        let refs: Vec<&SourceFile> = sources.iter().collect();
        let mut homes = cargo_homes(&project.path().join(file), &ImportIndex::build(&refs));
        homes.sort();
        homes
    }

    /// `path` under the canonical `project`, as the index keys it.
    fn canonical(project: &tempfile::TempDir, path: &str) -> PathBuf {
        project.path().canonicalize().unwrap().join(path)
    }

    const INCLUDES_SHARED_X: &str = "#[path = \"../../shared/x.rs\"]\nmod x;\n";

    #[test]
    fn cargo_homes_are_the_crates_including_a_loose_file() {
        let files = [
            ("a/Cargo.toml", "[package]\nname = \"a\"\n"),
            ("a/src/lib.rs", INCLUDES_SHARED_X),
            ("b/Cargo.toml", "[package]\nname = \"b\"\n"),
            ("b/src/main.rs", INCLUDES_SHARED_X),
            ("shared/x.rs", ""),
            ("shared/orphan.rs", ""),
        ];
        let project = fixture(&files);
        assert_eq!(
            homes_of(&project, &files, "shared/x.rs"),
            [
                (
                    canonical(&project, "a"),
                    canonical(&project, "a/src/lib.rs")
                ),
                (
                    canonical(&project, "b"),
                    canonical(&project, "b/src/main.rs")
                ),
            ]
        );
        assert!(homes_of(&project, &files, "shared/orphan.rs").is_empty());
    }

    #[test]
    fn cargo_homes_climb_a_chain_of_loose_files() {
        let files = [
            ("a/Cargo.toml", "[package]\nname = \"a\"\n"),
            ("a/src/lib.rs", INCLUDES_SHARED_X),
            ("shared/x.rs", "#[path = \"y.rs\"]\nmod y;\n"),
            ("shared/y.rs", ""),
        ];
        let project = fixture(&files);
        assert_eq!(
            homes_of(&project, &files, "shared/y.rs"),
            [(
                canonical(&project, "a"),
                canonical(&project, "a/src/lib.rs")
            )]
        );
    }

    #[test]
    fn package_args_select_the_member_including_a_loose_file() {
        let files = [
            ("ws/Cargo.toml", "[workspace]\nmembers = [\"a\", \"b\"]\n"),
            ("ws/a/Cargo.toml", "[package]\nname = \"a\"\n"),
            (
                "ws/a/src/lib.rs",
                "#[path = \"../../../shared/x.rs\"]\nmod x;\n",
            ),
            ("ws/b/Cargo.toml", "[package]\nname = \"b\"\n"),
            ("ws/b/src/lib.rs", ""),
            ("shared/x.rs", ""),
        ];
        let project = fixture(&files);
        let homes = homes_of(&project, &files, "shared/x.rs");
        assert_eq!(homes.len(), 1, "{homes:?}");
        let (root, anchor) = &homes[0];
        assert_eq!(cargo_package_args(root, &[anchor.as_path()]), ["-p", "a"]);
    }
}
