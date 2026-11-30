//! Backend enum — how a rule is enforced for a given language.
//!
//! A rule can be enforced several different ways per language:
//! - **TreeSitter**: in-process AST walk via a tree-sitter grammar. Maximum
//!   control, zero-subprocess latency, works for any language comply bundles
//!   a grammar for.
//! - **Text**: plain-text / regex / filesystem check. No AST needed — used
//!   for line counts, TODO scans, filename conventions. // comply-ignore: todo-needs-issue-link — mention, not marker.
//! - **Oxlint**: delegation to an oxlint rule. Comply registers the oxlint
//!   rule-id in the runtime-generated oxlintrc, then remaps the resulting
//!   diagnostic's rule-id + message back to our RuleMeta. From the user's
//!   perspective the rule belongs to comply.
//! - **Clippy** (v2): delegation to a clippy lint, same remap pattern.
//! - **Tsc** (v1.2): shell out to `tsc --noEmit`, filter diagnostics by error
//!   code. Used for type-aware rules.
//!
//! The engine picks the backend for `(rule, language)` and invokes it once
//! per file. TreeSitter and Text backends produce diagnostics directly;
//! Oxlint/Clippy/Tsc backends don't produce anything at check-time — instead
//! they contribute their rule-id to the generated config for the external
//! tool, and their diagnostics are remapped post-hoc.

use crate::config::Config;
#[cfg(test)]
use crate::config::default_static_config;
use crate::diagnostic::Diagnostic;
use crate::files::Language;
use crate::project::ProjectCtx;
use crate::rules::file_ctx::FileCtx;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Post-filter for a delegated rule's false-positive narrowing logic.
///
/// Implemented by rule-specific structs and attached to `Backend::Oxlint` /
/// `Backend::Tsgolint` variants. The dispatcher in `crate::oxlint` calls
/// `keep_with_project()` once per diagnostic; returning `false` drops the
/// diagnostic.
///
/// `source` is the full text of the file the diagnostic points to, loaded at
/// most once per file per `lint_files()` call. Rules that only need the path
/// or the diagnostic message can ignore `source`.
///
/// The dispatcher writes `diag.path` below the scan root, as `/a/b`.
/// Dir-name checks then never see the root's own parent dirs.
/// `on_disk` is the file itself, for manifest lookups.
pub trait PostFilter: Send + Sync {
    fn keep(&self, diag: &Diagnostic, source: Option<&str>) -> bool;

    /// Project-aware variant. The default delegates to [`keep`], so filters
    /// that only need the path/source override nothing. Filters that need
    /// parsed-manifest context (e.g. the nearest `package.json`'s `bin` field)
    /// override this instead and read it from `project`.
    ///
    /// [`keep`]: PostFilter::keep
    fn keep_with_project(
        &self,
        diag: &Diagnostic,
        on_disk: &Path,
        source: Option<&str>,
        project: &ProjectCtx,
    ) -> bool {
        let _ = (on_disk, project);
        self.keep(diag, source)
    }
}

/// Read-only context handed to in-process check implementations.
///
/// `config` carries the resolved per-project configuration (thresholds,
/// overrides). `project` exposes parsed manifests and framework detection
/// loaded once per run. `file` exposes per-file directives, RSC classification
/// and path-segment flags built per file in `dispatch_backends`.
///
/// `path_arc` is the same path as `path`, but reference-counted so rules can
/// hand it to `Diagnostic` without per-diagnostic `to_path_buf()` allocation.
/// The Arc is built once per file in `dispatch_with_lang`.
#[derive(Debug)]
pub struct CheckCtx<'a> {
    pub path: &'a Path,
    pub path_arc: Arc<Path>,
    pub source: &'a str,
    pub config: &'a Config,
    pub project: &'a ProjectCtx,
    pub file: &'a FileCtx,
    pub lang: Language,
    /// `path` below the repo root, built once in [`CheckCtx::new`].
    match_path: PathBuf,
    /// `match_path` below the nearest package, built on first use.
    below_package: std::sync::OnceLock<PathBuf>,
}

/// `path` below the project's match root, written `/a/b`.
/// Rules map another file's path here, never by hand.
pub(crate) fn match_path_of(path: &Path, project: &ProjectCtx) -> PathBuf {
    crate::rules::path_utils::path_for_matching(path, project.match_root()).into()
}

impl<'a> CheckCtx<'a> {
    /// The context of one file.
    /// Its match path is computed here, once per file.
    pub fn new(
        path: &'a Path,
        source: &'a str,
        config: &'a Config,
        project: &'a ProjectCtx,
        file: &'a FileCtx,
        lang: Language,
    ) -> Self {
        Self {
            path,
            path_arc: Arc::from(path),
            source,
            config,
            project,
            file,
            lang,
            match_path: match_path_of(path, project),
            below_package: std::sync::OnceLock::new(),
        }
    }

    /// Memoized `self.source.contains(needle)` — see
    /// [`crate::oxc_helpers::source_contains`]. Use this instead of
    /// `self.source.contains(...)` inside per-node `OxcCheck::run` to avoid
    /// O(n²) on large files (the guard is file-constant but `run` is per-node).
    pub fn source_contains(&self, needle: &str) -> bool {
        crate::oxc_helpers::source_contains(self.source, needle)
    }

    /// `path` below the repo root, written `/a/b`.
    /// Dir-name predicates read this, never the raw `path`.
    /// The repo's own parent dirs then never match.
    pub fn match_path(&self) -> &Path {
        &self.match_path
    }

    /// `match_path` without its leading `/`: `src/x.ts`.
    /// Config globs and file names read this form.
    pub fn relative_match_path(&self) -> &Path {
        self.match_path
            .strip_prefix("/")
            .unwrap_or(&self.match_path)
    }

    /// `match_path` below the file's nearest package.
    /// All of it when that package sits outside the root.
    pub fn below_package(&self) -> &Path {
        self.below_package.get_or_init(|| {
            let in_repo = self.match_path();
            let root = self.project.match_root();
            // Outside the root, a dir keeps its absolute path.
            // That path could prefix a path below the root.
            let package = self
                .project
                .nearest_package_json_dir(self.path)
                .filter(|dir| {
                    root.is_none_or(|root| crate::rules::path_utils::is_inside_root(dir, root))
                })
                .map(|dir| match_path_of(&dir, self.project));
            package
                .as_deref()
                .and_then(|dir| in_repo.strip_prefix(dir).ok())
                .unwrap_or(in_repo)
                .to_path_buf()
        })
    }
}

impl<'a> CheckCtx<'a> {
    /// Convenience constructor for unit tests. Uses the process-wide default
    /// config and empty `ProjectCtx` / `FileCtx` so rules that don't rely on
    /// project context pay nothing. Rules that *do* walk the filesystem via
    /// `ctx.project.nearest_*(path)` still work — the accessors walk disk
    /// themselves, they don't require a pre-loaded root.
    #[cfg(test)]
    pub fn for_test(path: &'a Path, source: &'a str) -> Self {
        let lang = Language::from_path(path).unwrap_or(Language::TypeScript);
        Self::new(
            path,
            source,
            default_static_config(),
            crate::project::default_static_project_ctx(),
            crate::rules::file_ctx::default_static_file_ctx(),
            lang,
        )
    }

    /// Same as `for_test` but with a caller-owned `ProjectCtx`. Use when a
    /// test needs to exercise framework-aware code paths (RSC detection,
    /// framework-scoped rules).
    #[cfg(test)]
    #[allow(dead_code)] // Chantier #2+ rules adopt this as they migrate.
    pub fn for_test_with_project(path: &'a Path, source: &'a str, project: &'a ProjectCtx) -> Self {
        let lang = Language::from_path(path).unwrap_or(Language::TypeScript);
        Self::new(
            path,
            source,
            default_static_config(),
            project,
            crate::rules::file_ctx::default_static_file_ctx(),
            lang,
        )
    }

    /// Same as `for_test` but with a caller-owned `FileCtx`. Use when a rule
    /// consumes `ctx.file.*` (RSC classification, directives, path segments).
    #[cfg(test)]
    pub fn for_test_with_file(
        path: &'a Path,
        source: &'a str,
        file: &'a crate::rules::file_ctx::FileCtx,
    ) -> Self {
        let lang = Language::from_path(path).unwrap_or(Language::TypeScript);
        Self::new(
            path,
            source,
            default_static_config(),
            crate::project::default_static_project_ctx(),
            file,
            lang,
        )
    }

    /// Full-control variant for tests that need both a custom `ProjectCtx`
    /// and a custom `FileCtx`.
    #[cfg(test)]
    pub fn for_test_full(
        path: &'a Path,
        source: &'a str,
        project: &'a ProjectCtx,
        file: &'a crate::rules::file_ctx::FileCtx,
    ) -> Self {
        let lang = Language::from_path(path).unwrap_or(Language::TypeScript);
        Self::new(path, source, default_static_config(), project, file, lang)
    }
}

/// Tree-sitter AST check. Rules implement either `check` (legacy full walk)
/// or `interested_kinds` + `visit_node` (multiplexed single walk).
pub trait AstCheck: Send + Sync {
    fn interested_kinds(&self) -> Option<&'static [&'static str]> {
        None
    }

    /// Optional list of literal substrings the rule needs in the source.
    ///
    /// When `Some(&[...])` the engine builds SIMD-accelerated searchers
    /// at startup and skips the rule on files where none match.
    fn prefilter(&self) -> Option<&'static [&'static str]> {
        None
    }

    // State must be 'static owned data — no Node<'tree> or &str into source.
    fn create_state(&self) -> Option<Box<dyn std::any::Any>> {
        None
    }

    fn visit_node(
        &self,
        node: tree_sitter::Node,
        ctx: &CheckCtx,
        state: Option<&mut dyn std::any::Any>,
        diagnostics: &mut Vec<Diagnostic>,
    ) {
        let _ = (node, ctx, state, diagnostics);
    }

    fn finish(
        &self,
        ctx: &CheckCtx,
        state: Option<Box<dyn std::any::Any>>,
        diagnostics: &mut Vec<Diagnostic>,
    ) {
        let _ = (ctx, state, diagnostics);
    }

    fn check(&self, ctx: &CheckCtx, tree: &tree_sitter::Tree) -> Vec<Diagnostic> {
        if let Some(kinds) = self.interested_kinds() {
            let mut state = self.create_state();
            let mut diagnostics = Vec::new();
            crate::rules::walker::walk_tree(tree, |node| {
                if kinds.contains(&node.kind()) {
                    self.visit_node(node, ctx, state.as_deref_mut(), &mut diagnostics);
                }
            });
            self.finish(ctx, state, &mut diagnostics);
            return diagnostics;
        }
        Vec::new()
    }
}

/// Re-export so rules don't need to depend on oxc_ast directly.
pub use oxc_ast::AstKind;
pub use oxc_ast::AstType;

/// oxc-based AST check. Rules implement either `run` (per-node dispatch
/// via `interested_kinds`) or `run_on_semantic` (full-program analysis).
///
/// Unlike `AstCheck`, there is no `create_state`/`finish` lifecycle.
/// `AstNodes` iteration is linear — stateful rules use `run_on_semantic`.
pub trait OxcCheck: Send + Sync {
    /// Which `AstType` variants this rule cares about. The engine builds
    /// a dispatch table from these — only matching nodes are passed to
    /// `run`. `AstType` is `#[repr(u8)]` so lookup is O(1).
    ///
    /// Return an empty slice to opt out of per-node dispatch (use
    /// `run_on_semantic` instead).
    fn interested_kinds(&self) -> &'static [AstType] {
        &[]
    }

    /// Optional SIMD prefilter — same semantics as `AstCheck::prefilter`.
    fn prefilter(&self) -> Option<&'static [&'static str]> {
        None
    }

    /// Called once per matching `AstNode`. Most rules implement this.
    fn run<'a>(
        &self,
        _node: &oxc_semantic::AstNode<'a>,
        _ctx: &CheckCtx,
        _semantic: &'a oxc_semantic::Semantic<'a>,
        _diagnostics: &mut Vec<Diagnostic>,
    ) {
    }

    /// Called once per file with the full `Semantic`. Use for rules that
    /// need cross-node analysis (scope walking, symbol enumeration).
    /// Default: no-op.
    fn run_on_semantic<'a>(
        &self,
        _semantic: &'a oxc_semantic::Semantic<'a>,
        _ctx: &CheckCtx,
    ) -> Vec<Diagnostic> {
        Vec::new()
    }
}

/// A text-only check — no AST needed.
pub trait TextCheck: Send + Sync {
    /// Optional list of literal substrings the rule needs in the source.
    ///
    /// Same semantics as `AstCheck::prefilter`: when `Some(&[...])` the
    /// engine skips the check on files whose source contains none of the
    /// literals. Default `None` means "always run".
    fn prefilter(&self) -> Option<&'static [&'static str]> {
        None
    }

    fn check(&self, ctx: &CheckCtx) -> Vec<Diagnostic>;
}

/// How a rule is enforced for one language.
///
/// `Debug` is hand-written below rather than derived: the `TreeSitter`
/// and `Text` variants carry `Box<dyn AstCheck>` / `Box<dyn TextCheck>`
/// trait objects, and adding `Debug` to those traits would force every
/// concrete check struct to implement Debug AND thread the bound through
/// the trait surface. The manual impl labels the variant and elides the
/// inner check, which is enough for diagnostics + assert messages.
#[non_exhaustive]
#[allow(dead_code)] // Oxlint/Clippy/Tsc variants land in later steps.
pub enum Backend {
    /// In-process tree-sitter AST walk.
    TreeSitter(Box<dyn AstCheck>),
    /// Plain-text / regex / filesystem check.
    Text(Box<dyn TextCheck>),
    /// Delegate to an oxlint rule. Comply enables the rule in the generated
    /// oxlintrc and remaps oxlint's diagnostic back to our RuleMeta.
    Oxlint {
        rule: &'static str,
        post_filter: Option<Arc<dyn PostFilter>>,
    },
    /// (v2) Delegate to a clippy lint — same remap pattern as Oxlint.
    Clippy { lint: &'static str },
    /// (v1.2) Shell out to `tsc --noEmit` and filter by diagnostic code.
    Tsc { codes: &'static [u32] },
    /// Delegate to a tsgolint rule (type-aware linting via typescript-go).
    /// Runs only while the rule is enabled for the project.
    Tsgolint {
        rule: &'static str,
        post_filter: Option<Arc<dyn PostFilter>>,
    },
    /// A custom type-aware rule executed by comply's own typescript-go
    /// sidecar (not a typescript-eslint rule). The rule id in `RuleMeta`
    /// selects the implementation in `crate::typeaware`. Runs only while the
    /// rule is enabled for the project.
    TypeAware,
    /// In-process oxc AST walk — native Rust, no FFI.
    Oxc(Box<dyn OxcCheck>),
}

impl std::fmt::Debug for Backend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::TreeSitter(_) => f.write_str("Backend::TreeSitter(<dyn AstCheck>)"),
            Self::Text(_) => f.write_str("Backend::Text(<dyn TextCheck>)"),
            Self::Oxlint { rule, .. } => write!(f, "Backend::Oxlint {{ rule: {rule:?} }}"),
            Self::Clippy { lint } => write!(f, "Backend::Clippy {{ lint: {lint:?} }}"),
            Self::Tsc { codes } => write!(f, "Backend::Tsc {{ codes: {codes:?} }}"),
            Self::Tsgolint { rule, .. } => write!(f, "Backend::Tsgolint {{ rule: {rule:?} }}"),
            Self::TypeAware => f.write_str("Backend::TypeAware"),
            Self::Oxc(_) => f.write_str("Backend::Oxc(<dyn OxcCheck>)"),
        }
    }
}

#[cfg(test)]
mod backend_tests {
    use super::*;

    #[test]
    fn match_path_is_built_once_per_file() {
        let mut project = ProjectCtx::empty();
        project.project_root = Some(std::path::PathBuf::from("/w/test/depot"));
        let ctx =
            CheckCtx::for_test_with_project(Path::new("/w/test/depot/src/a.ts"), "", &project);
        let first = ctx.match_path();
        let second = ctx.match_path();
        assert_eq!(AsRef::<Path>::as_ref(&first), Path::new("/src/a.ts"));
        let (first, second) = (
            AsRef::<Path>::as_ref(&first),
            AsRef::<Path>::as_ref(&second),
        );
        assert!(std::ptr::eq(first, second), "built again on each call");
    }

    // A package above the root prefixes no path below it.
    #[test]
    fn below_package_reads_below_the_root() {
        let machine = tempfile::TempDir::new().expect("temp dir");
        let repo = machine.path().join("resources/depot");
        std::fs::create_dir_all(repo.join("pkg")).expect("package dir");
        let manifest = r#"{"name":"m","dependencies":{"a":"1"}}"#;
        std::fs::write(machine.path().join("resources/package.json"), manifest).expect("stray");
        std::fs::write(repo.join("pkg/package.json"), manifest).expect("package");
        let mut project = ProjectCtx::empty();
        project.project_root = Some(repo.clone());
        for (file, below) in [
            ("src/x.ts", "/src/x.ts"),
            ("resources/x.ts", "/resources/x.ts"),
            ("pkg/resources/x.ts", "resources/x.ts"),
        ] {
            let path = repo.join(file);
            let ctx = CheckCtx::for_test_with_project(&path, "", &project);
            assert_eq!(ctx.below_package(), Path::new(below), "{file}");
        }
    }

    // The repo holds a copy of its parent's absolute path.
    // That parent's package still prefixes nothing below the root.
    #[cfg(unix)]
    #[test]
    fn below_package_ignores_a_package_outside_the_root() {
        let machine = tempfile::TempDir::new().expect("temp dir");
        let outside = machine.path().canonicalize().expect("canonical");
        let manifest = r#"{"name":"m","dependencies":{"a":"1"}}"#;
        std::fs::write(outside.join("package.json"), manifest).expect("package");
        let repo = outside.join("depot");
        let mirror = outside
            .strip_prefix("/")
            .expect("absolute")
            .join("resources/x.ts");
        std::fs::create_dir_all(repo.join(&mirror).parent().expect("dir")).expect("dirs");
        let mut project = ProjectCtx::empty();
        project.project_root = Some(repo.clone());
        let path = repo.join(&mirror);
        let ctx = CheckCtx::for_test_with_project(&path, "", &project);
        assert_eq!(ctx.below_package(), Path::new("/").join(&mirror));
    }

    // Rules read `ctx.match_path()`: only this file maps a path.
    #[test]
    fn only_the_backend_maps_paths() {
        let rules = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/rules");
        let mut offenders = Vec::new();
        for entry in ignore::Walk::new(&rules).filter_map(Result::ok) {
            let file = entry.path();
            if file == rules.join("backend.rs") || file.extension().is_none_or(|e| e != "rs") {
                continue;
            }
            let source = std::fs::read_to_string(file).expect("rule source");
            let primitives = if file == rules.join("path_utils.rs") {
                &MAPPERS[..]
            } else {
                &[]
            };
            for line in mapping_lines(&source, primitives) {
                offenders.push(format!("{}:{line}", file.display()));
            }
        }
        assert!(
            offenders.is_empty(),
            "map with `match_path_of`; mark a test-only file `#![cfg(test)]`: {offenders:?}"
        );
    }

    /// The `path_utils` fns that build the mapping itself.
    const MAPPERS: [&str; 3] = ["relative_to_root", "path_for_matching", "is_inside_root"];

    /// Lines mapping a path outside `cfg(test)` code and `primitives`.
    fn mapping_lines(source: &str, primitives: &[&str]) -> Vec<usize> {
        let calls: Vec<usize> = ["path_for_matching(", "relative_to_root("]
            .iter()
            .flat_map(|call| source.match_indices(call).map(|(at, _)| at))
            .collect();
        if calls.is_empty() {
            return Vec::new();
        }
        let tree = crate::project::parse_rust_source(source).expect("rule source parses");
        let mut lines: Vec<usize> = calls
            .into_iter()
            .filter(|&at| {
                let end = at.saturating_add(1);
                let Some(node) = tree.root_node().descendant_for_byte_range(at, end) else {
                    return false;
                };
                let defined = source[..at].ends_with("fn ");
                let in_tests = crate::rules::rust_helpers::cfg_gates_compilation(
                    node,
                    source.as_bytes(),
                    "test",
                );
                let in_primitive =
                    enclosing_fn_name(node, source).is_some_and(|name| primitives.contains(&name));
                let exempt = defined || in_tests || in_primitive;
                node.kind() == "identifier" && !exempt
            })
            .map(|at| source[..at].matches('\n').count().saturating_add(1))
            .collect();
        lines.sort_unstable();
        lines
    }

    /// The name of the fn whose body holds `node`.
    fn enclosing_fn_name<'s>(node: tree_sitter::Node, source: &'s str) -> Option<&'s str> {
        let mut cur = node.parent();
        while let Some(parent) = cur {
            if parent.kind() == "function_item" {
                let name = parent.child_by_field_name("name")?;
                return name.utf8_text(source.as_bytes()).ok();
            }
            cur = parent.parent();
        }
        None
    }

    struct DefaultAst;
    impl AstCheck for DefaultAst {}

    struct DefaultText;
    impl TextCheck for DefaultText {
        fn check(&self, _ctx: &CheckCtx) -> Vec<Diagnostic> {
            Vec::new()
        }
    }

    struct AstWithPrefilter;
    impl AstCheck for AstWithPrefilter {
        fn prefilter(&self) -> Option<&'static [&'static str]> {
            Some(&["foo", "bar"])
        }
    }

    #[test]
    fn ast_check_default_prefilter_is_none() {
        assert!(DefaultAst.prefilter().is_none());
    }

    #[test]
    fn text_check_default_prefilter_is_none() {
        assert!(DefaultText.prefilter().is_none());
    }

    #[test]
    fn ast_check_can_override_prefilter() {
        assert_eq!(AstWithPrefilter.prefilter(), Some(&["foo", "bar"][..]));
    }

    struct DefaultOxc;
    impl OxcCheck for DefaultOxc {}

    #[test]
    fn oxc_check_default_prefilter_is_none() {
        assert!(DefaultOxc.prefilter().is_none());
    }

    #[test]
    fn oxc_check_default_interested_kinds_empty() {
        assert!(DefaultOxc.interested_kinds().is_empty());
    }
}
