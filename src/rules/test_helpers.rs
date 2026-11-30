//! Unified test harness for comply rules.
//!
//! Each rule's backend file implements `RunRule` once; test call sites call
//! `run_rule(&Check, src, "t.ts")` without knowing whether the backend is
//! tree-sitter or OXC.
//!
//! # Entry points
//!
//! - [`run_rule`] — default project + file context, language from path
//! - [`run_rule_with_ctx`] — explicit project + file context
//! - [`run_rule_in_split_module`] — two real files on disk, for a rule that
//!   resolves the Rust module graph
//! - [`run_rule_in_crate`] — one file beside a real `Cargo.toml`, for a rule
//!   that reads the manifest
//! - [`run_oxc_rule_with_toml`] — an oxc rule under a project `comply.toml`
//! - [`run_rule_gated`] — applies the production `applies_to_file` gate
//! - [`run_rule_by_id`] — look up rule by string ID (for integration tests)
//! - [`run_oxc_check_with_config`] — an OXC check under a project `comply.toml`

#![cfg(test)]

use std::collections::BTreeSet;
use std::path::Path;
use std::path::PathBuf;
use std::sync::OnceLock;

use crate::diagnostic::{Diagnostic, Severity};
use crate::files::{Language, SourceFile};
use crate::project::ProjectCtx;
use crate::rules::RuleDef;
use crate::rules::backend::{AstCheck, Backend, CheckCtx, OxcCheck, TextCheck};
use crate::rules::file_ctx::FileCtx;
use crate::rules::meta::RuleMeta;
use oxc_allocator::Allocator;
use oxc_parser::Parser as OxcParser;
use oxc_semantic::{Semantic, SemanticBuilder};

/// A scan root under no dir name a predicate reads.
const NEUTRAL_ROOT: &str = "/w/depot";

/// The code whose literals name the dirs predicates read.
const PREDICATE_SOURCES: [&str; 2] = ["src/rules", "src/project"];

/// Calls that read a path one component at a time.
const COMPONENT_READS: [&str; 4] = [
    "as_os_str",
    "components()",
    "Component::Normal",
    "OsStr::new",
];

/// Words that name a `const` list of dirs: `LOCALE_DIRS`.
const DIR_LIST_WORDS: [&str; 3] = ["DIRS", "DIR_", "SEGMENTS"];

/// The most bytes in one trap root.
/// macOS caps a path at 1024 bytes, staged files included.
const TRAP_ROOT_BYTES_MAX: usize = 640;

/// Scan roots under every dir name a predicate reads.
/// The names come from the predicates' literals, never by hand.
pub(crate) fn trap_roots() -> &'static [String] {
    static ROOTS: OnceLock<Result<Vec<String>, String>> = OnceLock::new();
    match ROOTS.get_or_init(derive_trap_roots) {
        Ok(roots) => roots,
        Err(err) => panic!("deriving the trap roots: {err}"),
    }
}

/// The dir names read in [`PREDICATE_SOURCES`], packed into roots.
fn derive_trap_roots() -> Result<Vec<String>, String> {
    let crate_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut files = Vec::new();
    for dir in PREDICATE_SOURCES {
        for entry in ignore::Walk::new(crate_dir.join(dir)) {
            let file = entry.map_err(|err| err.to_string())?.into_path();
            if file.extension().is_some_and(|ext| ext == "rs") {
                files.push(file);
            }
        }
    }
    // Tests wait on this parse: it uses every CPU.
    let threads = std::thread::available_parallelism().map_or(1, usize::from);
    let mut names = BTreeSet::new();
    std::thread::scope(|scope| -> Result<(), String> {
        let workers: Vec<_> = files
            .chunks(files.len().div_ceil(threads).max(1))
            .map(|part| scope.spawn(move || dir_names_read_in(part)))
            .collect();
        for worker in workers {
            names.extend(
                worker
                    .join()
                    .map_err(|_| "an extraction thread panicked")??,
            );
        }
        Ok(())
    })?;
    if names.is_empty() {
        return Err(format!("no dir name read in {PREDICATE_SOURCES:?}"));
    }
    Ok(pack_under_roots(&names))
}

/// [`dir_names_read_by`] over each file of `files`.
fn dir_names_read_in(files: &[PathBuf]) -> Result<Vec<String>, String> {
    let mut names = Vec::new();
    for file in files {
        let source = std::fs::read_to_string(file).map_err(|err| err.to_string())?;
        names.extend(dir_names_read_by(&source)?);
    }
    Ok(names)
}

/// Dir names `source` reads, outside test code.
/// An edge-slash literal keeps its segments: `pages/api/`.
/// A bare name counts near a component read.
/// Or in a `const` list of dirs.
fn dir_names_read_by(source: &str) -> Result<Vec<String>, String> {
    let tree = crate::project::parse_rust_source(source).ok_or("a source that parses")?;
    let lines: Vec<&str> = source.lines().collect();
    let mut names = Vec::new();
    let mut stack = vec![tree.root_node()];
    while let Some(node) = stack.pop() {
        let mut cursor = node.walk();
        stack.extend(node.children(&mut cursor));
        if node.kind() != "string_literal" {
            continue;
        }
        let text = node
            .utf8_text(source.as_bytes())
            .map_err(|err| err.to_string())?;
        let literal = text.trim_start_matches('"').trim_end_matches('"');
        let name = if literal.starts_with('/') || literal.ends_with('/') {
            let segments: Vec<&str> = literal.split('/').filter(|s| !s.is_empty()).collect();
            let all_dirs = !segments.is_empty() && segments.iter().all(|s| is_dir_name(s));
            all_dirs.then(|| segments.join("/"))
        } else {
            let row = node.start_position().row;
            let is_read = || reads_components_near(&lines, row) || is_in_dir_list(node, source);
            (is_dir_name(literal) && is_read()).then(|| literal.to_string())
        };
        // Parent walks are costly. Only a name pays the cfg check.
        let in_tests =
            || crate::rules::rust_helpers::cfg_gates_compilation(node, source.as_bytes(), "test");
        names.extend(name.filter(|_| !in_tests()));
    }
    Ok(names)
}

/// True when `name` can be one dir of a path.
fn is_dir_name(name: &str) -> bool {
    let is_name_byte = |b: u8| b.is_ascii_alphanumeric() || b"_.@+-".contains(&b);
    !matches!(name, "" | "." | "..") && name.len() <= 64 && name.bytes().all(is_name_byte)
}

/// True when a line up to `row` reads path components.
fn reads_components_near(lines: &[&str], row: usize) -> bool {
    lines
        .iter()
        .take(row.saturating_add(1))
        .skip(row.saturating_sub(4))
        .any(|line| COMPONENT_READS.iter().any(|read| line.contains(read)))
}

/// True when `node` sits in a `const` list of dirs.
/// A `static` one counts too.
fn is_in_dir_list(node: tree_sitter::Node, source: &str) -> bool {
    let mut scope = node.parent();
    while let Some(decl) = scope {
        if matches!(decl.kind(), "const_item" | "static_item") {
            let name = decl.child_by_field_name("name");
            let name = name.and_then(|name| name.utf8_text(source.as_bytes()).ok());
            return name.is_some_and(|name| DIR_LIST_WORDS.iter().any(|word| name.contains(word)));
        }
        scope = decl.parent();
    }
    false
}

/// `names` packed under roots of at most [`TRAP_ROOT_BYTES_MAX`] bytes.
/// A name already inside a longer one is left out.
fn pack_under_roots(names: &BTreeSet<String>) -> Vec<String> {
    const TAIL: &str = "/depot";
    let inside = |name: &str, other: &str| {
        name != other && format!("/{other}/").contains(&format!("/{name}/"))
    };
    let mut roots: Vec<String> = Vec::new();
    for name in names {
        if names.iter().any(|other| inside(name, other)) {
            continue;
        }
        let joined = roots
            .last()
            .map_or(usize::MAX, |root| root.len().saturating_add(name.len()));
        if joined.saturating_add(TAIL.len()) >= TRAP_ROOT_BYTES_MAX {
            roots.push(String::from("/w"));
        }
        if let Some(root) = roots.last_mut() {
            root.push('/');
            root.push_str(name);
        }
    }
    for root in &mut roots {
        root.push_str(TAIL);
    }
    roots
}

/// The dir of a project nested in its repo.
const NESTED_PROJECT: &str = "nested";

/// Asserts `run` finds the same under every root.
/// The project and its indexed files are copied there.
/// The project sits at each root, then one dir below.
fn assert_same_findings_under_a_trap_root(
    path: &Path,
    src: &str,
    project: &ProjectCtx,
    run: &dyn Fn(&Path, &ProjectCtx, &FileCtx) -> Vec<Diagnostic>,
) -> std::io::Result<()> {
    let lang = Language::from_path(path).unwrap_or(Language::TypeScript);
    let on_disk = project.match_root().filter(|root| is_in_temp_dir(root));
    let indexed: Vec<&Path> = project
        .import_index()
        .indexed_paths()
        .filter(|file| file.is_file())
        .collect();
    assert!(
        indexed.len() <= STAGED_FILES_MAX,
        "too many indexed files to stage"
    );
    let staged = on_disk.is_some() || !indexed.is_empty();
    let findings = |repo: &str, nested: Option<&str>| -> std::io::Result<Vec<_>> {
        let stage = staged.then(tempfile::TempDir::new).transpose()?;
        let repo = match &stage {
            Some(stage) => stage.path().join(repo.trim_start_matches('/')),
            None => PathBuf::from(repo),
        };
        let root = nested.map_or_else(|| repo.clone(), |dir| repo.join(dir));
        if let Some(from) = on_disk {
            copy_tree(from, &root);
        }
        for file in &indexed {
            let target = project.moved_under(file, &root);
            if !target.exists() {
                std::fs::create_dir_all(target.parent().unwrap_or(&root))?;
                std::fs::copy(file, &target)?;
            }
        }
        let moved = project.rerooted(&repo, &root);
        let path = project.moved_under(path, &root);
        let file = FileCtx::build(&path, src, lang, &moved);
        Ok(run(&path, &moved, &file)
            .iter()
            .map(|d| (d.rule_id.to_string(), d.line, d.column))
            .collect())
    };
    for nested in [None, Some(NESTED_PROJECT)] {
        let neutral = findings(NEUTRAL_ROOT, nested)?;
        for trap_root in trap_roots() {
            assert_eq!(
                neutral,
                findings(trap_root, nested)?,
                "{} under {trap_root}, project in {nested:?}",
                path.display()
            );
        }
    }
    Ok(())
}

/// The most files a staged project may hold.
const STAGED_FILES_MAX: usize = 512;

/// True when `dir` sits below the system temp dir.
/// Tests build their projects there.
fn is_in_temp_dir(dir: &Path) -> bool {
    let canon = |p: &Path| std::fs::canonicalize(p).ok();
    dir.is_dir()
        && canon(dir)
            .zip(canon(&std::env::temp_dir()))
            .is_some_and(|(d, t)| d != t && d.starts_with(t))
}

/// Copies the files and dirs below `from` to `to`.
/// Links stay out.
/// Panics past [`STAGED_FILES_MAX`] files.
fn copy_tree(from: &Path, to: &Path) {
    let mut copied: usize = 0;
    let mut stack = vec![(from.to_path_buf(), to.to_path_buf())];
    while let Some((src, dst)) = stack.pop() {
        std::fs::create_dir_all(&dst).expect("staged dir");
        let entries = std::fs::read_dir(&src)
            .expect("project dir")
            .filter_map(|entry| {
                let entry = entry.expect("project entry");
                let kind = entry.file_type().expect("entry type");
                (!kind.is_symlink()).then(|| (kind.is_dir(), entry))
            });
        for (is_dir, entry) in entries {
            let target = dst.join(entry.file_name());
            if is_dir {
                stack.push((entry.path(), target));
            } else {
                copied = copied.saturating_add(1);
                assert!(
                    copied <= STAGED_FILES_MAX,
                    "{} holds too many files to stage",
                    from.display()
                );
                std::fs::copy(entry.path(), target).expect("staged file");
            }
        }
    }
}

// ── RunRule unified entry points ──────────────────────────────────────

/// Backend-agnostic test-dispatch trait. Each rule's backend file implements
/// this once; test call sites use `run_rule(&Check, src, "t.ts")` without
/// knowing whether the backend is tree-sitter or oxc.
pub trait RunRule: Send + Sync {
    fn meta(&self) -> &'static RuleMeta;
    fn execute_with_ctx(
        &self,
        src: &str,
        path: &Path,
        project: &ProjectCtx,
        file: &FileCtx,
    ) -> Vec<Diagnostic>;
}

/// Internal: run a tree-sitter AstCheck with explicit context.
pub(crate) fn run_ast_check(
    check: &dyn AstCheck,
    src: &str,
    path: &Path,
    project: &ProjectCtx,
    file: &FileCtx,
) -> Vec<Diagnostic> {
    let lang = Language::from_path(path).unwrap_or(Language::TypeScript);
    let mut parser = tree_sitter::Parser::new();
    let Some(tree) = crate::parsing::parse_with_grammar(&mut parser, lang, src.as_bytes()) else {
        return vec![];
    };
    run_ast_check_on(
        check,
        &CheckCtx::for_test_full(path, src, project, file),
        &tree,
    )
}

/// Runs `run` on `ctx`, after the trap-root guard.
/// Each run starts with fresh file caches.
/// The engine does the same per file.
fn guarded(ctx: &CheckCtx, run: &dyn Fn(&CheckCtx) -> Vec<Diagnostic>) -> Vec<Diagnostic> {
    let fresh = |c: &CheckCtx| {
        crate::oxc_helpers::reset_file_caches();
        run(c)
    };
    let replay =
        assert_same_findings_under_a_trap_root(ctx.path, ctx.source, ctx.project, &|p, pr, f| {
            fresh(&CheckCtx::new(p, ctx.source, ctx.config, pr, f, ctx.lang))
        });
    assert!(replay.is_ok(), "staging the trap-root replay: {replay:?}");
    fresh(ctx)
}

/// Runs an `AstCheck` behind the trap-root guard.
pub fn run_ast_check_on(
    check: &dyn AstCheck,
    ctx: &CheckCtx,
    tree: &tree_sitter::Tree,
) -> Vec<Diagnostic> {
    guarded(ctx, &|c| check.check(c, tree))
}

/// Runs a `TextCheck` on `ctx`, after the trap-root guard.
pub fn run_text_check(check: &dyn TextCheck, ctx: &CheckCtx) -> Vec<Diagnostic> {
    guarded(ctx, &|c| check.check(c))
}

/// Internal: run an OxcCheck with explicit context.
pub(crate) fn run_oxc_check(
    check: &dyn OxcCheck,
    src: &str,
    path: &Path,
    project: &ProjectCtx,
    file: &FileCtx,
) -> Vec<Diagnostic> {
    run_oxc_check_in(check, &CheckCtx::for_test_full(path, src, project, file))
}

/// Run an `OxcCheck` under a project whose `comply.toml` holds `toml`.
#[must_use]
pub fn run_oxc_rule_with_toml(
    check: &dyn OxcCheck,
    src: &str,
    path: impl AsRef<Path>,
    toml: &str,
) -> Vec<Diagnostic> {
    let dir = tempfile::TempDir::new().unwrap();
    std::fs::write(dir.path().join("comply.toml"), toml).unwrap();
    let config = crate::config::Config::load_from(dir.path()).unwrap();
    let mut ctx = CheckCtx::for_test(path.as_ref(), src);
    ctx.config = &config;
    run_oxc_check_in(check, &ctx)
}

/// [`run_oxc_rule_with_toml`] on `rel` below the scan root `root`.
pub fn run_oxc_rule_under_root(
    check: &dyn OxcCheck,
    src: &str,
    root: &str,
    rel: &str,
    toml: &str,
) -> anyhow::Result<Vec<Diagnostic>> {
    let dir = tempfile::TempDir::new()?;
    std::fs::write(dir.path().join("comply.toml"), toml)?;
    let config = crate::config::Config::load_from(dir.path())?;
    let mut project = ProjectCtx::empty();
    project.project_root = Some(PathBuf::from(root));
    let path = Path::new(root).join(rel);
    let lang = Language::from_path(&path).unwrap_or(Language::TypeScript);
    let file = crate::rules::file_ctx::default_static_file_ctx();
    let ctx = CheckCtx::new(&path, src, &config, &project, file, lang);
    Ok(run_oxc_check_in(check, &ctx))
}

/// Parses `ctx.source`, then runs `check` behind the guard.
fn run_oxc_check_in(check: &dyn OxcCheck, ctx: &CheckCtx) -> Vec<Diagnostic> {
    let source_type = crate::oxc_helpers::source_type_for_path(ctx.path);
    let allocator = Allocator::default();
    let parse_ret = OxcParser::new(&allocator, ctx.source, source_type).parse();
    let semantic = SemanticBuilder::new().build(&parse_ret.program).semantic;
    guarded(ctx, &|c| {
        if check.interested_kinds().is_empty() {
            return check.run_on_semantic(&semantic, c);
        }
        oxc_nodes(check, &semantic, c)
    })
}

/// Runs `run_on_semantic` of an `OxcCheck`, after the trap-root guard.
pub fn run_oxc_semantic_on<'a>(
    check: &dyn OxcCheck,
    semantic: &'a Semantic<'a>,
    ctx: &CheckCtx,
) -> Vec<Diagnostic> {
    guarded(ctx, &|c| check.run_on_semantic(semantic, c))
}

/// Runs an `OxcCheck` on each node of its kinds.
/// The trap-root guard runs first.
pub fn run_oxc_nodes_on<'a>(
    check: &dyn OxcCheck,
    semantic: &'a Semantic<'a>,
    ctx: &CheckCtx,
) -> Vec<Diagnostic> {
    guarded(ctx, &|c| oxc_nodes(check, semantic, c))
}

/// Findings of `check` on the nodes of its kinds.
fn oxc_nodes<'a>(
    check: &dyn OxcCheck,
    semantic: &'a Semantic<'a>,
    ctx: &CheckCtx,
) -> Vec<Diagnostic> {
    let kinds = check.interested_kinds();
    let mut diagnostics = Vec::new();
    for node in semantic.nodes().iter() {
        if kinds.contains(&node.kind().ty()) {
            check.run(node, ctx, semantic, &mut diagnostics);
        }
    }
    diagnostics
}

/// Run an OxcCheck on TypeScript `src` under a project `comply.toml`.
#[must_use]
pub fn run_oxc_check_with_config(
    check: &dyn OxcCheck,
    src: &str,
    comply_toml: &str,
) -> Vec<Diagnostic> {
    let project_dir = tempfile::TempDir::new().expect("tempdir");
    std::fs::write(project_dir.path().join("comply.toml"), comply_toml).expect("write cfg");
    let config = crate::config::Config::load_from(project_dir.path()).expect("load cfg");
    let path = Path::new("t.ts");
    let ctx = CheckCtx::new(
        path,
        src,
        &config,
        crate::project::default_static_project_ctx(),
        crate::rules::file_ctx::default_static_file_ctx(),
        Language::TypeScript,
    );
    run_oxc_check_in(check, &ctx)
}

/// Run a rule against `src`, using the language inferred from `path`.
/// Equivalent to the old `run_ts` / `run_oxc_ts` without explicit context.
#[must_use]
pub fn run_rule(check: &dyn RunRule, src: &str, path: impl AsRef<Path>) -> Vec<Diagnostic> {
    check.execute_with_ctx(
        src,
        path.as_ref(),
        crate::project::default_static_project_ctx(),
        crate::rules::file_ctx::default_static_file_ctx(),
    )
}

/// Write both files into a temporary crate, then run `check` on the child file.
/// A rule that resolves the module graph off disk — the visibility gate reads
/// the `mod` statement that declares the child — needs a real two-file layout,
/// which a single in-memory source cannot express. Each argument is a
/// `(path relative to the crate root, source)` pair.
#[must_use]
pub fn run_rule_in_split_module(
    check: &dyn RunRule,
    parent: (&str, &str),
    child: (&str, &str),
) -> Vec<Diagnostic> {
    run_rule_in_module_tree(check, &[parent, child])
}

/// Write every `(path relative to the crate root, source)` pair into a temporary
/// crate, then run `check` on the last one. A rule that walks the `mod` chain
/// from the crate root — the `#[cfg(test)]` gate can sit several files up — needs
/// every link of that chain present on disk, which the two-file
/// [`run_rule_in_split_module`] cannot express.
///
/// # Panics
///
/// Panics when `files` is empty: there is no file to run the rule on.
#[must_use]
pub fn run_rule_in_module_tree(check: &dyn RunRule, files: &[(&str, &str)]) -> Vec<Diagnostic> {
    let dir = tempfile::TempDir::new().unwrap();
    let mut leaf = None;
    for &(rel, src) in files {
        if let Some(dir_rel) = Path::new(rel).parent() {
            std::fs::create_dir_all(dir.path().join(dir_rel)).unwrap();
        }
        let path = dir.path().join(rel);
        std::fs::write(&path, src).unwrap();
        leaf = Some((path, src));
    }
    let (leaf_path, leaf_src) = leaf.expect("at least one file to run the rule on");
    run_rule(check, leaf_src, &leaf_path)
}

/// Manifest of a crate that exports procedural macros only.
pub const PROC_MACRO_CARGO_TOML: &str = "[package]\nname = \"derive-like\"\nversion = \"0.1.0\"\n\
    edition = \"2021\"\n\n[lib]\nproc-macro = true\n";

/// Manifest of a crate with no `[lib]` target, and no `src/lib.rs` beside it.
pub const BINARY_ONLY_CARGO_TOML: &str =
    "[package]\nname = \"cli\"\nversion = \"0.1.0\"\nedition = \"2021\"\n";

/// Manifest of an FFI bridge crate whose only library target is a C dynamic
/// library, so no Rust crate can depend on it.
pub const FFI_BRIDGE_CARGO_TOML: &str = "[package]\nname = \"bridge\"\nversion = \"0.1.0\"\n\
    edition = \"2021\"\n\n[lib]\ncrate-type = [\"cdylib\"]\n";

/// Manifest of a crate shipping both a C dynamic library and an `rlib`: Rust
/// consumers can still depend on it, so it is the negative control for
/// [`FFI_BRIDGE_CARGO_TOML`].
pub const CDYLIB_PLUS_RLIB_CARGO_TOML: &str = "[package]\nname = \"mixed\"\nversion = \"0.1.0\"\n\
    edition = \"2021\"\n\n[lib]\ncrate-type = [\"cdylib\", \"rlib\"]\n";

/// Manifest of an ordinary library crate, the negative control for the three above.
pub const LIB_CARGO_TOML: &str = "[package]\nname = \"normal-lib\"\nversion = \"0.1.0\"\n\
    edition = \"2021\"\n\n[lib]\nname = \"normal_lib\"\n";

/// Write `source` to `src/x.rs` of a temporary crate carrying `cargo_toml`, then
/// run `check` on it. A rule that reads the manifest — the `proc-macro` and
/// binary-only exemptions do — resolves comply's own manifest instead when the
/// file under test has no crate of its own.
#[must_use]
pub fn run_rule_in_crate(check: &dyn RunRule, cargo_toml: &str, source: &str) -> Vec<Diagnostic> {
    let dir = tempfile::TempDir::new().unwrap();
    std::fs::write(dir.path().join("Cargo.toml"), cargo_toml).unwrap();
    std::fs::create_dir_all(dir.path().join("src")).unwrap();
    let src_path = dir.path().join("src/x.rs");
    std::fs::write(&src_path, source).unwrap();
    run_rule(check, source, &src_path)
}

/// Run a rule with explicit project and file context.
#[must_use]
pub fn run_rule_with_ctx(
    check: &dyn RunRule,
    src: &str,
    path: impl AsRef<Path>,
    project: &ProjectCtx,
    file: &FileCtx,
) -> Vec<Diagnostic> {
    check.execute_with_ctx(src, path.as_ref(), project, file)
}

/// Run a rule on a file written next to a `Cargo.toml`, so manifest-aware
/// guards (e.g. the `proc-macro = true` exemption) resolve the temp crate's
/// manifest via `nearest_cargo_manifest`. Writes `cargo_toml` at the crate
/// root and `source` at `rel_src` (relative to that root), indexes both via
/// `ProjectCtx::for_test_with_files`, and runs `check` on the source file.
#[must_use]
pub fn run_rule_with_cargo(
    check: &dyn RunRule,
    cargo_toml: &str,
    source: &str,
    rel_src: &str,
) -> Vec<Diagnostic> {
    run_rule_in_indexed_files(check, &[("Cargo.toml", cargo_toml), (rel_src, source)])
}

/// Write every `(path relative to the temp root, source)` pair to disk, index
/// them all via `ProjectCtx::for_test_with_files`, then run `check` on the last
/// one. A rule that resolves a symbol across sibling files — a crate-scoped
/// index reading `indexed_paths()`, or the TS/JS `ImportIndex` reading another
/// module's export table — needs them indexed, which [`run_rule_in_module_tree`]
/// (default project context) does not do. Each file's language is inferred from
/// its extension.
///
/// # Panics
///
/// Panics when `files` is empty: there is no file to run the rule on.
#[must_use]
pub fn run_rule_in_indexed_files(check: &dyn RunRule, files: &[(&str, &str)]) -> Vec<Diagnostic> {
    use std::fs;
    use tempfile::TempDir;
    let dir = TempDir::new().expect("tempdir");
    let mut written = Vec::with_capacity(files.len());
    for &(rel, source) in files {
        let path = dir.path().join(rel);
        fs::create_dir_all(path.parent().expect("file parent")).expect("create dir");
        fs::write(&path, source).expect("write file");
        let language = Language::from_path(&path).unwrap_or(Language::Rust);
        written.push((SourceFile { path, language }, source));
    }
    let (leaf, leaf_source) = written
        .last()
        .expect("at least one file to run the rule on");
    let leaf_path = leaf.path.clone();
    let refs: Vec<&SourceFile> = written.iter().map(|(file, _)| file).collect();
    let project = ProjectCtx::for_test_with_files(&refs);
    run_rule_with_ctx(
        check,
        leaf_source,
        &leaf_path,
        &project,
        crate::rules::file_ctx::default_static_file_ctx(),
    )
}

/// Run a rule through the production applicability gate (`applies_to_file`).
/// Returns `[]` when the rule would be skipped for the given path (e.g., when
/// `meta.skip_in_test_dir = true` and the path is inside `__tests__/`).
#[must_use]
pub fn run_rule_gated(check: &dyn RunRule, src: &str, path: impl AsRef<Path>) -> Vec<Diagnostic> {
    let path = path.as_ref();
    let lang = Language::from_path(path).unwrap_or(Language::TypeScript);
    let project = crate::project::default_static_project_ctx();
    let file = FileCtx::build(path, src, lang, project);
    if !check.meta().applies_to_file(&file) {
        return vec![];
    }
    check.execute_with_ctx(src, path, project, &file)
}

/// Run a rule looked up by its string ID. Uses default project + file context.
/// Returns `[]` for backends that don't support in-process dispatch (Oxlint,
/// Clippy, Tsc, Tsgolint, TypeAware).
#[must_use]
pub fn run_rule_by_id(id: &str, src: &str, path: impl AsRef<Path>) -> Vec<Diagnostic> {
    let path = path.as_ref();
    let lang = Language::from_path(path).unwrap_or(Language::TypeScript);
    let rule = crate::rules::all_rule_defs_static()
        .iter()
        .find(|r| r.meta.id == id)
        .unwrap_or_else(|| panic!("rule not found: {id}"));
    let Some((_, backend)) = rule.backends.iter().find(|(l, _)| *l == lang) else {
        return vec![];
    };
    let project = crate::project::default_static_project_ctx();
    let file = crate::rules::file_ctx::default_static_file_ctx();
    match backend {
        Backend::TreeSitter(check) => run_ast_check(check.as_ref(), src, path, project, file),
        Backend::Oxc(check) => run_oxc_check(check.as_ref(), src, path, project, file),
        Backend::Text(check) => run_text_check(check.as_ref(), &CheckCtx::for_test(path, src)),
        _ => vec![],
    }
}

// ── Retained utility helpers ───────────────────────────────────────────

/// Build a temporary K8s project from in-memory YAML fixtures.
/// Returns `(tempdir, project, paths)` — drop `tempdir` last.
pub fn k8s_project_from_sources(
    sources: &[(&str, &str)],
) -> (tempfile::TempDir, ProjectCtx, Vec<PathBuf>) {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut paths = Vec::new();
    let mut files = Vec::new();
    for (name, source) in sources {
        let path = dir.path().join(name);
        std::fs::write(&path, source).expect("write yaml fixture");
        paths.push(path.clone());
        files.push(SourceFile {
            path,
            language: Language::Yaml,
        });
    }
    let refs: Vec<&SourceFile> = files.iter().collect();
    let project = ProjectCtx::for_test_with_files(&refs);
    (dir, project, paths)
}

/// Assert a Rust-only rule delegates to exact Clippy lint set.
pub fn assert_clippy_rule(rule: RuleDef, id: &str, severity: Severity, expected_lints: &[&str]) {
    assert_eq!(rule.meta.id, id);
    assert_eq!(rule.meta.severity, severity);
    assert_eq!(rule.backends.len(), expected_lints.len());
    let actual_lints: Vec<&str> = rule
        .backends
        .iter()
        .map(|(language, backend)| {
            assert_eq!(*language, Language::Rust);
            match backend {
                Backend::Clippy { lint } => *lint,
                other => panic!("expected Clippy backend, got {other:?}"),
            }
        })
        .collect();
    assert_eq!(actual_lints, expected_lints);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `run_rule_gated` must honour `skip_in_test_dir`.
    /// A rule with `skip_in_test_dir = true` should return no diagnostics for
    /// paths inside `__tests__/`, while the same rule does fire on normal paths.
    #[test]
    fn run_rule_gated_suppresses_in_test_dir() {
        // tailwind-no-arbitrary-z-index has skip_in_test_dir = true and a TSX backend.
        let src = r#"const X = () => <div className="z-[999]">hi</div>;"#;
        let rule = crate::rules::all_rule_defs_static()
            .iter()
            .find(|r| r.meta.id == "tailwind-no-arbitrary-z-index")
            .expect("rule should exist");
        // Verify the gate: applies_to_file must be false for __tests__/ paths.
        let lang = Language::Tsx;
        let project = crate::project::default_static_project_ctx();
        let test_file = FileCtx::build(
            std::path::Path::new("__tests__/page.tsx"),
            src,
            lang,
            project,
        );
        let normal_file = FileCtx::build(std::path::Path::new("app/page.tsx"), src, lang, project);
        assert!(
            rule.meta.applies_to_file(&normal_file),
            "rule must apply on a normal path"
        );
        assert!(
            !rule.meta.applies_to_file(&test_file),
            "skip_in_test_dir must suppress the rule inside __tests__/"
        );
    }

    // Each way a predicate names a dir counts.
    // Test code does not.
    #[test]
    fn dir_names_come_from_the_predicates_literals() -> Result<(), String> {
        let source = r#"
const LOCALE_DIRS: &[&str] = &["/locale/", "langs"];
const MESSAGES: &[&str] = &["oops"];
fn label() -> &'static str { "routes" }
fn is_api(path: &Path) -> bool {
    path.to_string_lossy().contains("/pages/api/")
}
fn is_vendored(path: &Path) -> bool {
    path.components().any(|c| c.as_os_str() == "vendor" || c.as_os_str() == ".")
}
#[cfg(test)]
mod tests { const X_DIRS: &[&str] = &["fixtures", "/spec/"]; }
"#;
        let mut names = dir_names_read_by(source)?;
        names.sort_unstable();
        assert_eq!(names, ["langs", "locale", "pages/api", "vendor"]);
        Ok(())
    }

    // Roots stay under the cap and keep each name whole.
    #[test]
    fn packed_roots_hold_every_name_within_the_cap() {
        let numbered = (0..200).map(|n| format!("dir{n}"));
        let names: BTreeSet<String> = numbered
            .chain(["pages/api", "api"].map(String::from))
            .collect();
        let roots = pack_under_roots(&names);
        assert!(roots.len() > 1, "{roots:?}");
        for root in &roots {
            assert!(root.len() <= TRAP_ROOT_BYTES_MAX, "{root}");
            assert!(
                root.starts_with("/w/") && root.ends_with("/depot"),
                "{root}"
            );
        }
        let joined = roots.join("\n");
        for name in ["dir0", "dir199", "pages/api"] {
            assert!(joined.contains(&format!("/{name}/")), "{name} in {joined}");
        }
        assert_eq!(joined.matches("/api/").count(), 1, "{joined}");
    }

    // The roots name what the rules read, as `pages/api/`.
    #[test]
    fn trap_roots_name_the_dirs_rules_read() {
        let roots = trap_roots().join("\n");
        for name in ["pages/api", "__tests__", "vendor", "locale"] {
            assert!(roots.contains(&format!("/{name}/")), "{name} in {roots}");
        }
    }
}
