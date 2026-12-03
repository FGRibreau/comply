//! The user's directory, and the project root comply lints from.
//! Upward walks from a path stop at the working directory.
//! So lints run from the root; paths are shown back.

use anyhow::{Context, Result};
use std::path::{Component, Path, PathBuf};

/// The user's directory, seen from the project root.
#[derive(Debug, Default)]
pub struct Invocation {
    /// The project root, absolute.
    root: PathBuf,
    /// The user's directory, absolute.
    dir: PathBuf,
    /// The user's directory from the root; empty at the root.
    rel: PathBuf,
    /// The scan path, resolved then as typed.
    scan: Option<(PathBuf, PathBuf)>,
}

impl Invocation {
    /// Stays in `dir`: nothing to resolve, nothing to rewrite.
    pub fn stay(dir: PathBuf) -> Self {
        Self {
            root: dir.clone(),
            dir,
            ..Self::default()
        }
    }

    /// The project root of `dir`, an absolute canonical directory.
    /// Git's top level first, then the nearest `comply.toml`, else `dir`.
    pub fn locate(dir: PathBuf) -> Result<Self> {
        let root = match crate::changed_lines::git_repo_root() {
            Some(top) => std::fs::canonicalize(&top)
                .with_context(|| format!("cannot resolve {}", top.display()))?,
            None => dir
                .ancestors()
                .find(|candidate| candidate.join(crate::config::CONFIG_FILE_NAME).is_file())
                .unwrap_or(&dir)
                .to_path_buf(),
        };
        // Work tree set elsewhere (`GIT_WORK_TREE`): stay here, as before.
        let Ok(rel) = dir.strip_prefix(&root).map(Path::to_path_buf) else {
            return Ok(Self::stay(dir));
        };
        Ok(Self {
            root,
            dir,
            rel,
            scan: None,
        })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn rel(&self) -> &Path {
        &self.rel
    }

    /// `typed`, relative to the user's directory, seen from the root.
    /// A path that leaves the root becomes absolute.
    pub fn resolve(&mut self, typed: &Path) -> PathBuf {
        if self.rel.as_os_str().is_empty() || typed.is_absolute() {
            return typed.to_path_buf();
        }
        // oxlint drops a leading `./`, the walk keeps it.
        // Findings group by path, so keep the typed form.
        let is_dotted = typed.components().next() == Some(Component::CurDir);
        let resolved = match lexical(&self.rel.join(typed)) {
            Some(inside) if inside.as_os_str().is_empty() => PathBuf::from("."),
            Some(inside) if is_dotted => Path::new(".").join(inside),
            Some(inside) => inside,
            None => {
                let outside = self.dir.join(typed);
                lexical(&outside).unwrap_or(outside)
            }
        };
        self.scan = Some((resolved.clone(), typed.to_path_buf()));
        resolved
    }

    /// `path`, from the root, as the user's directory names it.
    /// The identity at the root.
    pub fn display(&self, path: &Path) -> PathBuf {
        if self.rel.as_os_str().is_empty() {
            return path.to_path_buf();
        }
        if let Some((resolved, typed)) = &self.scan
            && let Ok(rest) = path.strip_prefix(resolved)
        {
            return if rest.as_os_str().is_empty() {
                typed.clone()
            } else {
                typed.join(rest)
            };
        }
        if path.is_absolute() {
            return path.to_path_buf();
        }
        let path = lexical(path).unwrap_or_else(|| path.to_path_buf());
        relative_to(&path, &self.rel)
    }
}

/// `path` with `.` dropped and each `..` applied.
/// `None` once a `..` climbs above the start.
fn lexical(path: &Path) -> Option<PathBuf> {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    return None;
                }
            }
            Component::Prefix(_) | Component::RootDir | Component::Normal(_) => {
                out.push(component);
            }
        }
    }
    Some(out)
}

/// `path` relative to `from`, both relative to the same directory.
fn relative_to(path: &Path, from: &Path) -> PathBuf {
    let common = path
        .components()
        .zip(from.components())
        .take_while(|(a, b)| a == b)
        .count();
    let mut out: PathBuf = from
        .components()
        .skip(common)
        .map(|_| Component::ParentDir)
        .collect();
    out.extend(path.components().skip(common));
    if out.as_os_str().is_empty() {
        out.push(".");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn from(rel: &str) -> Invocation {
        Invocation {
            root: PathBuf::from("/repo"),
            dir: Path::new("/repo").join(rel),
            rel: PathBuf::from(rel),
            scan: None,
        }
    }

    #[test]
    fn the_root_resolves_and_shows_paths_unchanged() {
        let mut at_root = from("");
        for typed in [".", "./src/", "src/sub", "../other", "/abs/x"] {
            assert_eq!(at_root.resolve(Path::new(typed)), Path::new(typed));
        }
        for path in ["./src/a.ts", "src/a.ts", "../x", "/abs/x"] {
            assert_eq!(at_root.display(Path::new(path)), Path::new(path));
        }
    }

    #[test]
    fn a_subdirectory_resolves_scan_paths_from_the_root() {
        let cases = [
            (".", "./src"),
            ("sub", "src/sub"),
            ("./sub/", "./src/sub"),
            ("sub/b.sql", "src/sub/b.sql"),
            ("..", "."),
            ("../other", "other"),
            ("../../up", "/up"),
            ("/abs/x", "/abs/x"),
        ];
        for (typed, resolved) in cases {
            assert_eq!(
                from("src").resolve(Path::new(typed)),
                Path::new(resolved),
                "{typed}"
            );
        }
    }

    #[test]
    fn a_subdirectory_shows_paths_as_main_did() {
        // Walked paths keep the typed form, oxlint's lose the `./`.
        let cases = [
            (".", "./src/a.sql", "./a.sql"),
            (".", "src/sub/c.ts", "sub/c.ts"),
            (".", "package.json", "../package.json"),
            ("sub", "src/sub/b.sql", "sub/b.sql"),
            ("./sub/", "./src/sub/b.sql", "./sub/b.sql"),
            ("./sub/", "src/sub/c.ts", "sub/c.ts"),
            ("sub/b.sql", "src/sub/b.sql", "sub/b.sql"),
            ("../other", "other/d.sql", "../other/d.sql"),
            ("..", "./top.sql", "../top.sql"),
            ("../../up", "/up/x.sql", "../../up/x.sql"),
            (".", "/elsewhere/x.sql", "/elsewhere/x.sql"),
        ];
        for (typed, path, shown) in cases {
            let mut invocation = from("src");
            invocation.resolve(Path::new(typed));
            assert_eq!(
                invocation.display(Path::new(path)),
                Path::new(shown),
                "{typed} {path}"
            );
        }
    }

    #[test]
    fn git_modes_show_paths_from_the_users_directory() {
        let invocation = from("src/sub");
        let cases = [
            ("src/sub/b.sql", "b.sql"),
            ("src/a.sql", "../a.sql"),
            ("other/d.sql", "../../other/d.sql"),
            ("src/sub", "."),
        ];
        for (path, shown) in cases {
            assert_eq!(
                invocation.display(Path::new(path)),
                Path::new(shown),
                "{path}"
            );
        }
    }

    #[test]
    fn lexical_refuses_to_climb_above_the_start() {
        assert_eq!(lexical(Path::new("a/./b/../c")), Some(PathBuf::from("a/c")));
        assert_eq!(lexical(Path::new("a/../..")), None);
        assert_eq!(lexical(Path::new("/a/../../x")), None);
    }
}
