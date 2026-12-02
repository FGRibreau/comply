//! File discovery — finds lintable files via directory walk or git diff.
//!
//! - `ScanMode::All` → directory walk via `ignore` crate (standard_filters
//!   excludes .git/, node_modules/, target/). Also honors `.gitignore`,
//!   `.ignore`, and a comply-specific `.complyignore` (same gitignore
//!   syntax — useful to skip files in comply without affecting git). A
//!   tsconfig still loads a skipped file for type-aware rules. Hidden
//!   dot-directories are skipped. Well-known config dirs (`.storybook/`,
//!   `.vscode/`) are kept. Their real ES imports must reach the
//!   cross-file import index.
//! - Git modes → shell out to `git diff` / `git show` and validate exit
//!   status (silent empty output used to mask real failures). The paths git
//!   lists go through the same `.complyignore` files as the walk.
//! - Each file is classified by extension into a Language; unknown
//!   extensions are silently skipped.

use anyhow::{Context, Result};
use ignore::WalkBuilder;
use ignore::gitignore::{Gitignore, GitignoreBuilder};
use rustc_hash::{FxHashMap, FxHashSet};
use std::ffi::OsStr;
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::process::Command;

use crate::cli::ScanMode;

const TS_EXTENSIONS: &[&str] = &["ts", "mts", "cts"];
const TSX_EXTENSIONS: &[&str] = &["tsx", "jsx"];
const JS_EXTENSIONS: &[&str] = &["js", "mjs", "cjs"];
const RUST_EXTENSIONS: &[&str] = &["rs"];
const VUE_EXTENSIONS: &[&str] = &["vue"];
const TOML_EXTENSIONS: &[&str] = &["toml"];
const JSON_EXTENSIONS: &[&str] = &["json"];
const CSS_EXTENSIONS: &[&str] = &["css"];
const YAML_EXTENSIONS: &[&str] = &["yml", "yaml"];
const DOCKERFILE_EXTENSIONS: &[&str] = &["dockerfile"];
const SQL_EXTENSIONS: &[&str] = &["sql"];
const MARKDOWN_EXTENSIONS: &[&str] = &["md", "mdx"];
const HTML_EXTENSIONS: &[&str] = &["html", "htm"];

/// A discovered file tagged with its detected language.
#[derive(Debug)]
pub struct SourceFile {
    pub path: PathBuf,
    pub language: Language,
}

/// The detected source language. TS and Tsx are kept distinct so the engine
/// can pick the correct tree-sitter grammar — TSX requires `LANGUAGE_TSX`,
/// otherwise JSX syntax produces ERROR nodes and bogus diagnostics.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Language {
    /// Plain `.ts` / `.mts` / `.cts`.
    TypeScript,
    /// `.tsx` / `.jsx` — needs the JSX-aware grammar.
    Tsx,
    /// Plain JavaScript `.js` / `.mjs` / `.cjs`.
    /// The TypeScript grammar handles it, being a strict superset.
    JavaScript,
    /// Rust source `.rs`.
    Rust,
    /// Vue Single-File Component `.vue` — parsed with the bundled
    /// `tree-sitter-vue-updated` grammar, which exposes the template's
    /// elements and directives. The `<script>` body is one opaque token,
    /// so rules reading script code extract and re-parse the block.
    Vue,
    /// TOML configuration file `.toml` — text-based rules only, parsed
    /// on demand by individual rules via the `toml` crate.
    Toml,
    /// JSON data file `.json` — text-based rules only, parsed on demand
    /// by individual rules via the `serde_json` crate. Used for i18n
    /// translation files, config files, etc.
    Json,
    /// CSS stylesheet `.css` — text-based rules only.
    Css,
    /// YAML file `.yml` / `.yaml` — text-based rules only. Used for
    /// Kubernetes manifests, docker-compose, GitHub Actions workflows.
    Yaml,
    /// Dockerfile — text-based rules only. Matched by extension
    /// `.dockerfile` or by filename starting with `Dockerfile`.
    Dockerfile,
    /// SQL file `.sql` — text-based rules only.
    Sql,
    /// Markdown / MDX documentation `.md` / `.mdx`. Indexed only for the ESM
    /// `import` statements at the top of the file (an MDX toolchain processes
    /// these at build time), so a component consumed exclusively from a
    /// docs page is recorded as a real cross-file usage. No tree-sitter grammar
    /// is bundled; no lint rule targets it.
    Markdown,
    /// HTML document `.html` / `.htm`. Indexed only for the local
    /// `<script src="…">` bundler entries it declares (Parcel/Vite/plain-ESM load
    /// the app from an HTML file), so the entry module a `<script>` points at —
    /// and everything it transitively imports — is recorded as reachable. No
    /// tree-sitter grammar is bundled; no lint rule targets it.
    Html,
    /// nginx config: `nginx.conf`, `*.nginx`, `*.conf[.template]` under `nginx/`.
    /// Detected by the scan only; text-based rules only.
    Nginx,
}

impl Language {
    /// Short suffix used as the language qualifier in per-language config
    /// keys, e.g. `[rules."id-length.ts"]`. Matches the canonical file
    /// extension for the language.
    pub fn config_suffix(self) -> &'static str {
        match self {
            Language::TypeScript => "ts",
            Language::Tsx => "tsx",
            Language::JavaScript => "js",
            Language::Rust => "rs",
            Language::Vue => "vue",
            Language::Toml => "toml",
            Language::Json => "json",
            Language::Css => "css",
            Language::Yaml => "yaml",
            Language::Dockerfile => "dockerfile",
            Language::Sql => "sql",
            Language::Markdown => "md",
            Language::Html => "html",
            Language::Nginx => "nginx",
        }
    }

    /// True for a language indexed only for the cross-file imports it declares
    /// and dispatched to no lint engine (Markdown / HTML). A file in such
    /// a language is never visited by a rule, so it must never be chosen as a
    /// once-per-project anchor: a cross-file rule keyed to that anchor would find
    /// no dispatched file matching it and silently emit nothing.
    pub fn is_import_index_only(self) -> bool {
        matches!(self, Language::Markdown | Language::Html)
    }

    /// True when a cross-file analysis judges files of this language.
    /// Such a verdict reads the rest of the file's package.
    /// A language added later counts until shown otherwise.
    pub fn is_judged_across_files(self) -> bool {
        !matches!(
            self,
            Language::Toml
                | Language::Json
                | Language::Sql
                | Language::Markdown
                | Language::Html
                | Language::Nginx
        )
    }

    /// True if the language is a TypeScript/JavaScript variant — used by the
    /// orchestrator to dispatch to oxlint.
    pub fn is_typescript_family(self) -> bool {
        matches!(
            self,
            Language::TypeScript | Language::Tsx | Language::JavaScript
        )
    }

    /// Detect the language from a file path's extension. Returns `None`
    /// for extensions comply doesn't recognize. Used by the LSP server,
    /// which receives URIs from the editor and needs to decide whether
    /// the buffer is in scope before running the lint pass.
    pub fn from_path(path: &Path) -> Option<Self> {
        let name = path.file_name()?.to_str()?;
        if name.ends_with(".d.ts")
            || name.ends_with(".d.mts")
            || name.ends_with(".d.cts")
            || name.ends_with(".d.tsx")
        {
            return None;
        }
        // Files with no extension (e.g. `Dockerfile`, `Dockerfile.prod`) must be
        // checked by name BEFORE the extension-based early-return below.
        if name == "Dockerfile" || name.starts_with("Dockerfile.") {
            return Some(Language::Dockerfile);
        }
        let ext = path.extension()?.to_str()?;
        if TS_EXTENSIONS.contains(&ext) {
            Some(Language::TypeScript)
        } else if TSX_EXTENSIONS.contains(&ext) {
            Some(Language::Tsx)
        } else if JS_EXTENSIONS.contains(&ext) {
            Some(Language::JavaScript)
        } else if RUST_EXTENSIONS.contains(&ext) {
            Some(Language::Rust)
        } else if VUE_EXTENSIONS.contains(&ext) {
            Some(Language::Vue)
        } else if TOML_EXTENSIONS.contains(&ext) {
            Some(Language::Toml)
        } else if JSON_EXTENSIONS.contains(&ext) {
            Some(Language::Json)
        } else if CSS_EXTENSIONS.contains(&ext) {
            Some(Language::Css)
        } else if YAML_EXTENSIONS.contains(&ext) {
            Some(Language::Yaml)
        } else if SQL_EXTENSIONS.contains(&ext) {
            Some(Language::Sql)
        } else if MARKDOWN_EXTENSIONS.contains(&ext) {
            Some(Language::Markdown)
        } else if HTML_EXTENSIONS.contains(&ext) {
            Some(Language::Html)
        } else if DOCKERFILE_EXTENSIONS.contains(&ext)
            || path
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n == "Dockerfile" || n.starts_with("Dockerfile."))
        {
            Some(Language::Dockerfile)
        } else {
            None
        }
    }
}

/// True when `path` holds JavaScript source rather than TypeScript. Rules use
/// it when a construct means different things in the two languages, since
/// [`Language`] alone cannot tell `.jsx` from `.tsx`.
pub fn is_javascript_source(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(|ext| ext.to_str()) else {
        return false;
    };
    // `.jsx` is JavaScript too; `TSX_EXTENSIONS` claims it only so the parser
    // picks the JSX-aware grammar.
    JS_EXTENSIONS.contains(&ext) || ext == "jsx"
}

/// The directory the run's path scan judges.
/// The first scan of the run sets it.
static SCAN_ROOT: std::sync::OnceLock<Option<PathBuf>> = std::sync::OnceLock::new();

/// `start` and its ancestors, up to its repository's root.
/// A config above that root is not the repo's.
/// Outside any repository, up to the current directory.
/// A scan above it climbs up to the scanned directory.
pub(crate) fn ancestors_in_repo(start: &Path) -> impl Iterator<Item = &Path> {
    ancestors_up_to(start, |ancestors| {
        repo_root_among(ancestors).or_else(|| {
            let cwd = current_dir_among(ancestors)?;
            Some(cwd).max(scan_root_among(ancestors))
        })
    })
}

/// `start` and its ancestors, up to its superproject's root.
/// Outside any repository, up to the scanned directory.
/// A start outside it stops at the current directory.
pub(crate) fn ancestors_in_scan(start: &Path) -> impl Iterator<Item = &Path> {
    ancestors_up_to(start, |ancestors| {
        superproject_root_among(ancestors)
            .or_else(|| scan_root_among(ancestors))
            .or_else(|| current_dir_among(ancestors))
    })
}

/// `start` and its ancestors, up to the one `root_among` picks.
/// Without one, every ancestor.
fn ancestors_up_to(
    start: &Path,
    root_among: impl Fn(&[&Path]) -> Option<usize>,
) -> impl Iterator<Item = &Path> {
    let ancestors: Vec<&Path> = start.ancestors().collect();
    let kept = root_among(&ancestors).map_or(ancestors.len(), |at| at.saturating_add(1));
    ancestors.into_iter().take(kept)
}

/// Where `ancestors` reach their repository's root, if they do.
fn repo_root_among(ancestors: &[&Path]) -> Option<usize> {
    ancestors.iter().position(|dir| dir.join(".git").exists())
}

/// Where `ancestors` reach their superproject's root, if they do.
/// A submodule's root gives way to its superproject's.
/// Any other repository is its own superproject.
fn superproject_root_among(ancestors: &[&Path]) -> Option<usize> {
    let at = repo_root_among(ancestors)?;
    let superproject = ancestors.get(at).and_then(|root| superproject_of(root));
    let found = superproject.and_then(|superproject| {
        ancestors
            .iter()
            .position(|dir| dir.canonicalize().is_ok_and(|dir| dir == superproject))
    });
    Some(found.unwrap_or(at))
}

/// Read cap for a `.git` link file, one line long.
const GIT_LINK_CAP: u64 = 4096;

/// The superproject whose `.git/modules` hold `root`'s repository.
/// A linked worktree's link names `.git/worktrees` instead.
fn superproject_of(root: &Path) -> Option<PathBuf> {
    let mut link = String::new();
    std::fs::File::open(root.join(".git"))
        .ok()?
        .take(GIT_LINK_CAP)
        .read_to_string(&mut link)
        .ok()?;
    let gitdir = root.join(link.strip_prefix("gitdir:")?.trim());
    let gitdir = gitdir.canonicalize().ok()?;
    let modules = gitdir
        .ancestors()
        .find(|dir| dir.ends_with(".git/modules"))?;
    modules.parent()?.parent().map(Path::to_path_buf)
}

/// Where `ancestors` reach the scanned directory, if they do.
fn scan_root_among(ancestors: &[&Path]) -> Option<usize> {
    let root = SCAN_ROOT.get()?.as_deref()?;
    ancestors
        .iter()
        .position(|dir| dir.canonicalize().is_ok_and(|dir| dir == root))
}

/// The directory a path scan of `path` judges.
fn scanned_dir(path: &Path) -> Option<PathBuf> {
    let path = std::path::absolute(path).ok()?;
    let dir = if path.is_dir() {
        path.as_path()
    } else {
        path.parent()?
    };
    dir.canonicalize().ok()
}

/// Where `ancestors` reach the current directory, if they do.
/// A start elsewhere keeps every ancestor.
fn current_dir_among(ancestors: &[&Path]) -> Option<usize> {
    let cwd = std::env::current_dir().ok()?;
    ancestors
        .iter()
        .position(|dir| dir.canonicalize().is_ok_and(|dir| dir == cwd))
}

/// `mode` with each revision it names resolved to its commit.
/// Every git call then reads that one commit.
pub(crate) fn resolve_revisions(mode: ScanMode) -> Result<ScanMode> {
    Ok(match mode {
        ScanMode::Commit(rev) => ScanMode::Commit(commit_of(&rev)?),
        ScanMode::Range(from, to) => ScanMode::Range(commit_of(&from)?, commit_of(&to)?),
        unnamed => unnamed,
    })
}

/// The full sha of the commit `rev` names.
/// A leading dash is refused: git would read an option.
/// A tree, a blob or an unknown name is refused.
fn commit_of(rev: &str) -> Result<String> {
    if rev.starts_with('-') {
        let what = format!(
            "{} starts with a dash, as no branch or tag name does, so comply judged nothing. \
             Name the commit by its sha",
            crate::output::one_line(rev)
        );
        return Err(crate::toolchain::ToolchainError::Unusable { what }.into());
    }
    let mut cmd = Command::new("git");
    cmd.args(["rev-parse", "--verify", "--quiet"])
        .arg(format!("{rev}^{{commit}}"));
    let output = run_git(&mut cmd, "git rev-parse --verify")?;
    let sha = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    if !output.status.success() || sha.is_empty() {
        let what = format!(
            "{} names no commit in this repository, so comply judged nothing",
            crate::output::one_line(rev)
        );
        return Err(crate::toolchain::ToolchainError::Unusable { what }.into());
    }
    Ok(sha)
}

/// Discover files to lint based on the resolved scan mode.
/// A git scope also returns what differs from its revision.
#[must_use = "discovered files must be linted or the scan was wasted"]
pub fn discover(mode: &ScanMode) -> Result<(Vec<SourceFile>, Option<Divergence>)> {
    let files = match mode {
        ScanMode::All(path) => {
            SCAN_ROOT.get_or_init(|| scanned_dir(path));
            return Ok((walk(path, None)?, None));
        }
        ScanMode::WorkingTree => git_diff_files(&[])?,
        ScanMode::Staged => git_diff_files(&["--cached"])?,
        // `HEAD~1 HEAD` — without the second `HEAD`, git diffs against the
        // working tree and mixes unstaged changes into "last commit" results.
        ScanMode::LastCommit => git_diff_files(&["HEAD~1", "HEAD"])?,
        ScanMode::Commit(sha) => git_show_files(sha)?,
        ScanMode::Range(from, to) => git_diff_files(&[from.as_str(), to.as_str()])?,
    };
    let top = git_toplevel(Path::new("."))?;
    // `git show` lists paths from the repository root, `git diff --relative`
    // from the working directory.
    let base = if matches!(mode, ScanMode::Commit(_)) {
        top.clone()
    } else {
        working_directory()?
    };
    // comply reads the configs of an ignored file too.
    let listed: Vec<PathBuf> = files
        .iter()
        .map(|file| absolute(&base, &file.path))
        .collect();
    let files = drop_complyignored(files, &base, &top);
    let files = drop_eslint_ignored(files, &working_directory()?, &base);
    let divergence = Divergence::of(mode, &top)?;
    if let Some(divergence) = &divergence {
        divergence.refuse_stale(&base, &files)?;
        divergence.refuse_decisive(&listed)?;
    }
    Ok((files, divergence))
}

/// The files a path scan of `path` finds.
/// No file it reads may diverge, configs included.
pub fn walk(path: &Path, divergence: Option<&Divergence>) -> Result<Vec<SourceFile>> {
    let (files, entered) = walk_directory(path)?;
    // The walk reads each `.complyignore` at and below `path`.
    // A subdirectory scan also obeys those above.
    // They stop at the repository root.
    // Outside a repository, none apply.
    let dir = if path.is_dir() {
        path
    } else {
        path.parent().unwrap_or(path)
    };
    let Ok(top) = git_toplevel(dir) else {
        return Ok(files);
    };
    let files = drop_complyignored(files, &working_directory()?, &top);
    // A git-scoped run walks here to index files.
    // What it reads must match the judged revision.
    let read = files.iter().map(|file| file.path.as_path());
    refuse_divergent(divergence, read, "reads them for its cross-file rules")?;
    refuse_divergent_configs(divergence, &entered)?;
    Ok(files)
}

/// What differs on disk from the revision comply judges.
/// comply reads the disk.
/// So no file it reads may differ.
pub struct Divergence {
    /// The repository root.
    top: PathBuf,
    /// The differing files, untracked ones included, as absolute paths.
    paths: FxHashSet<PathBuf>,
    /// The judged revision: the index, or a commit.
    against: String,
    /// How to make the disk match it.
    remedy: String,
}

/// The most differing files comply sorts through.
const DIVERGENT_PATHS: usize = 100_000;

impl Divergence {
    /// What differs on disk from the revision `mode` judges.
    /// `None` when comply judges the disk itself.
    fn of(mode: &ScanMode, top: &Path) -> Result<Option<Self>> {
        let rev = match mode {
            ScanMode::All(_) | ScanMode::WorkingTree => return Ok(None),
            ScanMode::Staged => None,
            ScanMode::LastCommit => Some("HEAD"),
            ScanMode::Commit(sha) => Some(sha.as_str()),
            ScanMode::Range(_, to) => Some(to.as_str()),
        };
        let (against, remedy) = match rev {
            None => (
                "the index".to_owned(),
                "Stage them whole, or set the rest aside with \
                 `git stash push --keep-index --include-untracked`"
                    .to_owned(),
            ),
            Some(rev) => (
                rev.to_owned(),
                format!(
                    "Check out {rev} first, or set the changes aside with \
                     `git stash push --include-untracked`"
                ),
            ),
        };
        let mut changed = Command::new("git");
        changed.current_dir(top).args([
            "diff",
            "-z",
            "--name-only",
            "--no-renames",
            "--ignore-submodules=all",
            "--no-relative",
        ]);
        changed.args(rev);
        let mut untracked = Command::new("git");
        untracked
            .current_dir(top)
            .args(["ls-files", "-z", "--others", "--exclude-standard"]);
        let mut paths = FxHashSet::default();
        for (cmd, label) in [(changed, "git diff"), (untracked, "git ls-files --others")] {
            let stdout = git_stdout(cmd, label)?;
            paths.extend(git_names(&stdout)?.into_iter().map(|name| top.join(name)));
        }
        if paths.len() > DIVERGENT_PATHS {
            let what = format!(
                "more than {DIVERGENT_PATHS} files differ from {against}, so comply cannot \
                 tell which of them it reads. {remedy}"
            );
            return Err(crate::toolchain::ToolchainError::Unusable { what }.into());
        }
        Ok(Some(Self {
            top: top.to_path_buf(),
            paths,
            against,
            remedy,
        }))
    }

    /// Refuses each of `files` whose disk copy differs.
    /// comply reads the disk, not the scope it names.
    fn refuse_stale(&self, base: &Path, files: &[SourceFile]) -> Result<()> {
        let why = format!(
            "their working-tree copy differs from {}, and comply reads the working tree. {}",
            self.against, self.remedy
        );
        let gaps: Vec<(PathBuf, String)> = files
            .iter()
            .filter(|file| self.paths.contains(&absolute(base, &file.path)))
            .map(|file| (file.path.clone(), why.clone()))
            .collect();
        crate::toolchain::refuse_unanalyzed(&gaps)
    }

    /// Refuses the differing files comply reads to decide on `listed`.
    /// Configs count in a listed file's directory and above.
    /// So do the locale files beside a listed one.
    fn refuse_decisive(&self, listed: &[PathBuf]) -> Result<()> {
        let mut dirs: FxHashSet<PathBuf> = FxHashSet::default();
        for dir in listed.iter().filter_map(|path| path.parent()) {
            for up in ancestors_in_repo(dir) {
                // A known directory brought its ancestors already.
                if !dirs.insert(up.to_path_buf()) {
                    break;
                }
            }
        }
        let locale_dirs: FxHashSet<&Path> = listed
            .iter()
            .filter(|path| is_read_beside(path))
            .filter_map(|path| path.parent())
            .collect();
        let is_beside = |path: &Path| {
            is_read_beside(path) && path.parent().is_some_and(|dir| locale_dirs.contains(dir))
        };
        let mut found: Vec<&Path> = self
            .paths
            .iter()
            .map(PathBuf::as_path)
            .filter(|path| is_config_in(path, &dirs) || is_beside(path))
            .collect();
        found.sort_unstable();
        self.refuse(&found, TO_DECIDE)
    }

    /// Refuses the differing configs of `dirs`.
    fn refuse_configs_in(&self, dirs: &FxHashSet<PathBuf>) -> Result<()> {
        let mut found: Vec<&Path> = self
            .paths
            .iter()
            .map(PathBuf::as_path)
            .filter(|path| is_config_in(path, dirs))
            .collect();
        found.sort_unstable();
        self.refuse(&found, TO_DECIDE)
    }

    /// Refuses `read`, differing files comply read as `how` says.
    fn refuse(&self, read: &[&Path], how: &str) -> Result<()> {
        if read.is_empty() {
            return Ok(());
        }
        let shown: Vec<&Path> = read
            .iter()
            .map(|path| path.strip_prefix(&self.top).unwrap_or(path))
            .collect();
        let what = format!(
            "these file(s) differ from {}, and comply {how}:{}\n{}",
            self.against,
            crate::toolchain::named_paths(&shown, crate::toolchain::NAMED_FILES),
            self.remedy
        );
        Err(crate::toolchain::ToolchainError::Unusable { what }.into())
    }
}

/// Refuses the differing files of `read`.
/// `how` says why comply read them.
/// `None`, for a run judging the disk, refuses nothing.
pub fn refuse_divergent<'a>(
    divergence: Option<&Divergence>,
    read: impl IntoIterator<Item = &'a Path>,
    how: &str,
) -> Result<()> {
    let Some(divergence) = divergence else {
        return Ok(());
    };
    let cwd = working_directory()?;
    let mut found: Vec<PathBuf> = read
        .into_iter()
        .map(|path| absolute(&cwd, path))
        .filter(|path| divergence.paths.contains(path))
        .collect();
    found.sort_unstable();
    found.dedup();
    let found: Vec<&Path> = found.iter().map(PathBuf::as_path).collect();
    divergence.refuse(&found, how)
}

/// Refuses the differing files under `dir` that `reads` picks.
/// `None`, for a run judging the disk, refuses nothing.
pub fn refuse_divergent_under(
    divergence: Option<&Divergence>,
    dir: &Path,
    reads: impl Fn(&Path) -> bool,
    how: &str,
) -> Result<()> {
    let Some(divergence) = divergence else {
        return Ok(());
    };
    let dir = absolute(&working_directory()?, dir);
    let mut found: Vec<&Path> = divergence
        .paths
        .iter()
        .map(PathBuf::as_path)
        .filter(|path| path.starts_with(&dir) && reads(path))
        .collect();
    found.sort_unstable();
    divergence.refuse(&found, how)
}

/// Refuses the differing configs of the directories a walk `entered`.
/// `None`, for a run judging the disk, refuses nothing.
fn refuse_divergent_configs(
    divergence: Option<&Divergence>,
    entered: &FxHashSet<PathBuf>,
) -> Result<()> {
    let Some(divergence) = divergence else {
        return Ok(());
    };
    let cwd = working_directory()?;
    let dirs: FxHashSet<PathBuf> = entered.iter().map(|dir| absolute(&cwd, dir)).collect();
    divergence.refuse_configs_in(&dirs)
}

/// Refuses the judged `files` another comply.toml than `applied` governs.
/// A run applies one comply.toml, found from its first file.
/// Only a git scope refuses: a path scan is exempt.
pub fn refuse_foreign_configs(
    mode: &ScanMode,
    files: &[SourceFile],
    applied: Option<&Path>,
) -> Result<()> {
    if matches!(mode, ScanMode::All(_)) {
        return Ok(());
    }
    let cwd = working_directory()?;
    let top = git_toplevel(&cwd)?;
    // `git show` lists paths from the repository root.
    let base = if matches!(mode, ScanMode::Commit(_)) {
        &top
    } else {
        &cwd
    };
    let applied = applied.map(|dir| absolute(&cwd, &dir.join(crate::config::CONFIG_FILE_NAME)));
    let shown = |path: &Path| crate::output::path_line(path.strip_prefix(&top).unwrap_or(path));
    let applied_name = applied
        .as_deref()
        .map_or_else(|| "comply's defaults".to_owned(), shown);
    let shown_home = |home: &Path| {
        let name = shown(home);
        if name.is_empty() {
            "the repository root".to_owned()
        } else {
            name
        }
    };
    let why = |own: Option<&Path>| match own {
        Some(config) => format!(
            "they fall under {}, but this run applied {applied_name}, and a run \
             applies one comply.toml. Run comply from {} for them, apart from the others",
            shown(config),
            config.parent().map_or_else(String::new, shown_home)
        ),
        None => format!(
            "they fall under no comply.toml, but this run applied {applied_name}, and a \
             run applies one comply.toml. Judge them apart from the others"
        ),
    };
    let mut governing: FxHashMap<PathBuf, Option<PathBuf>> = FxHashMap::default();
    let gaps: Vec<(PathBuf, String)> = files
        .iter()
        .filter_map(|file| {
            let path = absolute(base, &file.path);
            let dir = path.parent()?;
            let own = governing
                .entry(dir.to_path_buf())
                .or_insert_with(|| crate::config::find_comply_toml(dir));
            (*own != applied).then(|| (file.path.clone(), why(own.as_deref())))
        })
        .collect();
    crate::toolchain::refuse_unanalyzed(&gaps)
}

/// The files comply reads to decide, by name.
/// Their directory does not matter.
/// Each list comes from the code that opens files.
const DECISION_NAMES: &[&str] = &[
    "comply.toml",
    ".complyignore",
    ".ignore",
    ".gitignore",
    "Cargo.toml",
    "clippy.toml",
    ".clippy.toml",
    "package.json",
    "pnpm-workspace.yaml",
    "deno.json",
    "deno.jsonc",
    ".eslintignore",
    ".eslint-ignore",
    "book.toml",
    "schema.prisma",
    ".env.example",
    "wrangler.toml",
    "wrangler.json",
    "wrangler.jsonc",
    ".dev.vars",
    "_routes.json",
    "partykit.json",
    "registry.json",
    "ng-package.json",
    "BUILD.bazel",
    "index.html",
];

/// Name prefixes of config files, whatever their extension.
const DECISION_PREFIXES: &[&str] = &[
    "tsconfig",
    "jsconfig",
    "eslint.config.",
    ".eslintrc",
    ".babelrc",
    "babel.config",
    "vite.config",
    "vitest.config",
    "nuxt.config",
    "next.config",
    "react-router.config",
    "tailwind.config",
    "jest.config",
    "playwright.config",
    "metro.config",
    "webpack.config",
    "rsbuild.config",
    "rspack.config",
    "karma.conf",
];

/// Declaration files: never linted, but read for types and imports.
const DECLARATION_SUFFIXES: &[&str] = &[".d.ts", ".d.mts", ".d.cts", ".d.tsx"];

/// The cargo configs comply reads, inside a `.cargo` directory.
const CARGO_CONFIG_NAMES: &[&str] = &["config", "config.toml"];

/// Why comply reads a config or exclusion file.
const TO_DECIDE: &str = "reads them to decide what it lints and how";

/// Whether comply reads the config `path` in `dirs`.
fn is_config_in(path: &Path, dirs: &FxHashSet<PathBuf>) -> bool {
    is_decision_file(path) && config_home(path).is_some_and(|dir| dirs.contains(dir))
}

/// The directory a config at `path` applies from.
/// A cargo config applies from above its `.cargo` directory.
fn config_home(path: &Path) -> Option<&Path> {
    let dir = path.parent()?;
    if dir.ends_with(".cargo") {
        dir.parent()
    } else {
        Some(dir)
    }
}

/// Whether a rule reads `path` beside a judged file.
/// The i18n rules read every locale file of its directory.
fn is_read_beside(path: &Path) -> bool {
    path.extension().is_some_and(|ext| ext == "json")
}

/// Whether `path` names a file comply reads to decide.
fn is_decision_file(path: &Path) -> bool {
    let name = path.file_name().and_then(OsStr::to_str).unwrap_or_default();
    let is_cargo_config = path
        .parent()
        .is_some_and(|dir| dir.ends_with(".cargo") && CARGO_CONFIG_NAMES.contains(&name));
    DECISION_NAMES.contains(&name)
        || DECISION_PREFIXES
            .iter()
            .any(|prefix| name.starts_with(prefix))
        || DECLARATION_SUFFIXES
            .iter()
            .any(|suffix| name.ends_with(suffix))
        || is_cargo_config
}

/// `path` from `cwd`, its `.` and `..` resolved by name.
fn absolute(cwd: &Path, path: &Path) -> PathBuf {
    let mut resolved = PathBuf::new();
    for part in cwd.join(path).components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                resolved.pop();
            }
            other => resolved.push(other),
        }
    }
    resolved
}

/// Drop what ESLint ignores, as a walk of `scan_root` does.
/// Its config ignores cover every language.
/// Its ignore files cover the TypeScript family only.
fn drop_eslint_ignored(files: Vec<SourceFile>, scan_root: &Path, base: &Path) -> Vec<SourceFile> {
    let by_config = crate::project::eslint_ignore::load(scan_root);
    let by_file = crate::project::eslint_ignore::load_ignore_files(scan_root);
    let ignores = |matcher: &Option<Gitignore>, path: &Path| {
        matcher.as_ref().is_some_and(|gi| {
            path.starts_with(gi.path()) && gi.matched_path_or_any_parents(path, false).is_ignore()
        })
    };
    files
        .into_iter()
        .filter(|file| {
            let path = base.join(&file.path);
            !ignores(&by_config, &path)
                && !(file.language.is_typescript_family() && ignores(&by_file, &path))
        })
        .collect()
}

fn working_directory() -> Result<PathBuf> {
    std::env::current_dir()
        .and_then(|cwd| cwd.canonicalize())
        .context("failed to resolve the working directory")
}

/// Drop the files a `.complyignore` excludes. The walk gets this from the
/// `ignore` crate; git lists paths itself, so every `.complyignore` between
/// `top` and the file applies, the deepest one deciding, as in the walk.
fn drop_complyignored(files: Vec<SourceFile>, base: &Path, top: &Path) -> Vec<SourceFile> {
    let mut matchers: FxHashMap<PathBuf, Option<Gitignore>> = FxHashMap::default();
    files
        .into_iter()
        .filter(|file| {
            let path = base.join(&file.path);
            let ignored = path
                .ancestors()
                .skip(1)
                .take_while(|dir| dir.starts_with(top))
                .find_map(|dir| {
                    let matcher = matchers
                        .entry(dir.to_path_buf())
                        .or_insert_with(|| complyignore_in(dir));
                    let decision = matcher.as_ref()?.matched_path_or_any_parents(&path, false);
                    (!decision.is_none()).then(|| decision.is_ignore())
                });
            !ignored.unwrap_or(false)
        })
        .collect()
}

/// The `.complyignore` of `dir`, if it has one that parses.
fn complyignore_in(dir: &Path) -> Option<Gitignore> {
    let file = dir.join(".complyignore");
    if !file.is_file() {
        return None;
    }
    let mut builder = GitignoreBuilder::new(dir);
    if builder.add(&file).is_some() {
        return None;
    }
    builder.build().ok()
}

/// The absolute root of the repository that holds `dir`.
fn git_toplevel(dir: &Path) -> Result<PathBuf> {
    let mut cmd = Command::new("git");
    cmd.arg("-C")
        .arg(dir)
        .args(["rev-parse", "--show-toplevel"]);
    let output = run_git(&mut cmd, "git rev-parse --show-toplevel")?;
    if !output.status.success() {
        return Err(git_failure("git rev-parse --show-toplevel", &output).into());
    }
    let top = std::str::from_utf8(&output.stdout)
        .context("git output contained non-UTF-8 bytes — paths cannot be safely processed")?;
    Ok(PathBuf::from(top.trim_end()))
}

/// Walk a directory tree and classify every file.
const EXCLUDED_DIRS: &[&str] = &[
    "node_modules",
    "target",
    "dist",
    "build",
    ".output",
    "coverage",
    "plans",
    "documents",
    ".git",
    "vendor",
    "vendors",
    "vendored",
    "external",
    "third-party",
    "third_party",
];

/// Hidden (dot-prefixed) directories that hold real TypeScript/JavaScript with
/// genuine ES `import` statements: `.storybook/main.ts` imports framework
/// presets and addons, `.vscode/` holds editor task/extension scripts, and
/// `.vitepress/` is the VitePress documentation-site config dir whose build-time
/// modules (`config.ts`, `vite.config.ts`, plugins) import from project source.
/// The directory walk filters hidden files by default, so these imports never
/// reach the cross-file import index — making the packages and modules they
/// import look unused. Walking these well-known config dirs registers their
/// imports as real usage.
const SCANNED_CONFIG_DOT_DIRS: &[&str] = &[".storybook", ".vitepress", ".vscode"];

/// True if any path segment is a hidden directory that is *not* a known config
/// dir we deliberately scan. The directory walk disables the `ignore` crate's
/// hidden filter so config dot-dirs can be reached, so this restores the
/// "skip hidden" behaviour for every other dot-path.
fn is_hidden_non_config(path: &Path) -> bool {
    path.iter().filter_map(|seg| seg.to_str()).any(|seg| {
        seg.starts_with('.') && seg != "." && seg != ".." && !SCANNED_CONFIG_DOT_DIRS.contains(&seg)
    })
}

/// The outermost directory between `root` and `file` the walk prunes.
/// Both paths must share one form, as canonical paths do.
pub fn pruned_ancestor(root: &Path, file: &Path) -> Option<PathBuf> {
    let below = file.parent()?.strip_prefix(root).ok()?;
    let mut dir = root.to_path_buf();
    below.iter().find_map(|name| {
        dir.push(name);
        let name = name.to_str()?;
        let is_pruned = EXCLUDED_DIRS.contains(&name) || is_hidden_non_config(Path::new(name));
        is_pruned.then(|| dir.clone())
    })
}

/// Build the directory walker comply uses to scan a project: standard ignore
/// files plus the project's own `.complyignore`/ESLint exclusions, with
/// `EXCLUDED_DIRS` and non-config hidden paths pruned. Shared by every
/// directory-scan entry point so they observe identical exclusion semantics.
fn project_walker(path: &Path) -> ignore::Walk {
    // Honor the project's own ESLint config-based exclusions (flat-config
    // `ignores`, `ignorePatterns`, package.json eslintConfig) as a blanket walk
    // prune — these are directory/build-artifact patterns safe to skip for every
    // language. The file-based `.eslintignore` / `.eslint-ignore` are handled
    // separately in `walk_directory`, scoped to the TypeScript family, because
    // they routinely list non-JS globs (`*.rs`) that must not prune other
    // languages.
    let eslint_ignore = crate::project::eslint_ignore::load(path);
    // The root itself may be a hidden/absolute path; only entries *below* it are
    // checked against the hidden filter, so strip the root prefix first.
    let root = path.to_path_buf();
    WalkBuilder::new(path)
        .standard_filters(true)
        // Disable the crate's blanket hidden filter so config dot-dirs are
        // reachable; `filter_entry` below re-prunes every other hidden path.
        .hidden(false)
        .add_custom_ignore_filename(".complyignore")
        .filter_entry(move |entry| {
            let is_dir = entry.file_type().is_some_and(|ft| ft.is_dir());
            if is_dir
                && let Some(name) = entry.file_name().to_str()
                && EXCLUDED_DIRS.contains(&name)
            {
                return false;
            }
            // Re-prune hidden paths the crate's `hidden` filter would have
            // dropped, except the config dot-dirs we deliberately scan. Only
            // segments below the scan root count, so a hidden root stays in.
            if let Ok(rel) = entry.path().strip_prefix(&root)
                && is_hidden_non_config(rel)
            {
                return false;
            }
            // Prune directories matching a config-derived ignore so their
            // subtree is never walked; also drops individual matching files.
            if let Some(gi) = &eslint_ignore
                && gi.matched(entry.path(), is_dir).is_ignore()
            {
                return false;
            }
            true
        })
        .build()
}

/// The files a walk of `path` classifies.
/// Also every directory it enters.
fn walk_directory(path: &Path) -> Result<(Vec<SourceFile>, FxHashSet<PathBuf>)> {
    // ESLint's file-based ignores (`.eslintignore` / `.eslint-ignore`, commonly
    // a `.prettierignore` symlink) list non-JS globs like `*.rs` that ESLint
    // never lints, so they only exclude files in the TypeScript family — never
    // Rust or any other language. Built once, matched per file below.
    let eslint_ignore_files = crate::project::eslint_ignore::load_ignore_files(path);
    let mut files = Vec::new();
    let mut entered = FxHashSet::default();
    for entry in project_walker(path) {
        let entry = entry.context("failed to read directory entry")?;
        if entry.file_type().is_some_and(|ft| ft.is_dir()) {
            entered.insert(entry.path().to_path_buf());
            continue;
        }
        if !entry.file_type().is_some_and(|ft| ft.is_file()) {
            continue;
        }
        if let Some(sf) = classify(entry.path()) {
            if sf.language.is_typescript_family()
                && let Some(gi) = &eslint_ignore_files
                && gi.matched_path_or_any_parents(&sf.path, false).is_ignore()
            {
                continue;
            }
            files.push(sf);
        }
    }
    Ok((files, entered))
}

/// TypeScript declaration files (`.d.ts`, `.d.mts`, `.d.cts`, `.d.tsx`) under
/// `path`, using the same walk exclusions as the lint scan (`project_walker`).
/// The TypeScript-family `.eslintignore` filter lives in `walk_directory` and
/// does not apply here — declaration files are never in the lint set anyway,
/// and keeping their references maximizes cross-file usage coverage. Declaration
/// files
/// are dropped from the linted source set, but they carry real
/// `import`/`export … from`/`declare module` references; cross-file rules that
/// reason about dependency usage scan them through this function. Best-effort:
/// unreadable directory entries are skipped rather than aborting the walk.
#[must_use]
pub fn discover_declaration_files(path: &Path) -> Vec<PathBuf> {
    project_walker(path)
        .filter_map(|entry| {
            let entry = entry.ok()?;
            if !entry.file_type().is_some_and(|ft| ft.is_file()) {
                return None;
            }
            let name = entry.path().file_name()?.to_str()?;
            (name.ends_with(".d.ts")
                || name.ends_with(".d.mts")
                || name.ends_with(".d.cts")
                || name.ends_with(".d.tsx"))
            .then(|| entry.path().to_path_buf())
        })
        .collect()
}

/// `git diff --name-only` with the given args. Used for working-tree, staged,
/// last-commit, and range modes.
fn git_diff_files(args: &[&str]) -> Result<Vec<SourceFile>> {
    let mut cmd = Command::new("git");
    cmd.arg("diff")
        .args(args)
        .args(["-z", "--name-only", "--diff-filter=d", "--relative"]);
    capture_git_output(cmd, "git diff")
}

/// `git show --name-only` for a single commit — handles initial and merge
/// commits, which `git diff <sha>~1 <sha>` cannot.
fn git_show_files(sha: &str) -> Result<Vec<SourceFile>> {
    let mut cmd = Command::new("git");
    cmd.args([
        "show",
        "-z",
        "--name-only",
        "--pretty=format:",
        "--diff-filter=d",
    ])
    .arg(sha);
    capture_git_output(cmd, "git show")
}

/// Spawn git, validate exit status, then classify the output paths.
/// Centralizes the bail-on-error pattern so future git modes can't forget it.
fn capture_git_output(cmd: Command, label: &str) -> Result<Vec<SourceFile>> {
    parse_git_output(&git_stdout(cmd, label)?)
}

/// The stdout of the git `cmd` named `label`.
/// The command must succeed.
fn git_stdout(mut cmd: Command, label: &str) -> Result<Vec<u8>> {
    let output = run_git(&mut cmd, label)?;
    if !output.status.success() {
        return Err(git_failure(label, &output).into());
    }
    Ok(output.stdout)
}

/// The gap of the git command `label` that failed.
/// Its `output` says how.
pub(crate) fn git_failure(
    label: &str,
    output: &std::process::Output,
) -> crate::toolchain::ToolchainError {
    let what = format!(
        "{label} failed (exit {}): {}",
        output.status.code().unwrap_or(-1),
        crate::runner_helpers::excerpt(&output.stderr)
    );
    crate::toolchain::ToolchainError::Unusable { what }
}

/// Runs the git `cmd` named `label`, within `GIT_TIMEOUT`.
pub(crate) fn run_git(cmd: &mut Command, label: &str) -> Result<std::process::Output> {
    let timeout = crate::runner_helpers::GIT_TIMEOUT;
    let Some(output) = crate::runner_helpers::run_bounded(cmd, timeout, label)? else {
        let what = format!("{label} ran past {}s", timeout.as_secs());
        return Err(crate::toolchain::ToolchainError::Unusable { what }.into());
    };
    Ok(output)
}

/// The files comply lints among `-z` git output.
fn parse_git_output(stdout: &[u8]) -> Result<Vec<SourceFile>> {
    let names = git_names(stdout)?;
    Ok(names
        .into_iter()
        .filter_map(|name| classify(Path::new(name)))
        .collect())
}

/// The NUL-separated paths of `-z` git output.
/// Git quotes no name there.
/// A non-UTF-8 path bails, never corrupted by a lossy decode.
fn git_names(stdout: &[u8]) -> Result<Vec<&str>> {
    stdout
        .split(|&byte| byte == 0)
        .filter(|entry| !entry.is_empty())
        .map(|entry| {
            std::str::from_utf8(entry)
                .context("git output contained non-UTF-8 bytes — paths cannot be safely processed")
        })
        .collect()
}

/// The language comply reads the file at `path` in.
/// `None` for a file comply skips.
pub(crate) fn language_of(path: &Path) -> Option<Language> {
    classify(path).map(|file| file.language)
}

/// Returns None for unsupported extensions (silently skipped).
fn classify(path: &Path) -> Option<SourceFile> {
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
    let is_declaration_file = [".d.ts", ".d.mts", ".d.cts", ".d.tsx"]
        .iter()
        .any(|suffix| name.ends_with(suffix));
    if is_declaration_file {
        return None;
    }
    let is_nginx_name = name == "nginx.conf" || name.ends_with(".nginx");
    let is_conf = name.ends_with(".conf") || name.ends_with(".conf.template");
    let is_conf_under_nginx_dir = is_conf
        && path
            .parent()
            .is_some_and(|dir| dir.components().any(|c| c.as_os_str() == "nginx"));
    if is_nginx_name || is_conf_under_nginx_dir {
        return Some(SourceFile {
            path: path.to_path_buf(),
            language: Language::Nginx,
        });
    }
    let language = if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
        if TS_EXTENSIONS.contains(&ext) {
            Language::TypeScript
        } else if TSX_EXTENSIONS.contains(&ext) {
            Language::Tsx
        } else if JS_EXTENSIONS.contains(&ext) {
            Language::JavaScript
        } else if RUST_EXTENSIONS.contains(&ext) {
            Language::Rust
        } else if VUE_EXTENSIONS.contains(&ext) {
            Language::Vue
        } else if TOML_EXTENSIONS.contains(&ext) {
            Language::Toml
        } else if JSON_EXTENSIONS.contains(&ext) {
            Language::Json
        } else if CSS_EXTENSIONS.contains(&ext) {
            Language::Css
        } else if YAML_EXTENSIONS.contains(&ext) {
            Language::Yaml
        } else if SQL_EXTENSIONS.contains(&ext) {
            Language::Sql
        } else if MARKDOWN_EXTENSIONS.contains(&ext) {
            Language::Markdown
        } else if HTML_EXTENSIONS.contains(&ext) {
            Language::Html
        } else if DOCKERFILE_EXTENSIONS.contains(&ext) {
            Language::Dockerfile
        } else {
            return None;
        }
    } else if path
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n == "Dockerfile" || n.starts_with("Dockerfile."))
    {
        Language::Dockerfile
    } else {
        return None;
    };
    Some(SourceFile {
        path: path.to_path_buf(),
        language,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    // A linked worktree's link names `.git/worktrees`.
    // The workspace search stops at the worktree.
    #[test]
    fn the_workspace_search_stops_at_a_linked_worktree() {
        let dir = tempfile::tempdir().expect("tempdir");
        let main = dir.path().canonicalize().unwrap().join("main");
        std::fs::create_dir_all(main.join(".git/worktrees/wt")).unwrap();
        std::fs::create_dir_all(main.join("wt/member")).unwrap();
        let gitdir = main.join(".git/worktrees/wt");
        let link = format!("gitdir: {}\n", gitdir.display());
        std::fs::write(main.join("wt/.git"), link).unwrap();
        let member = main.join("wt/member");
        let last = ancestors_in_scan(&member).last();
        assert_eq!(last, Some(main.join("wt").as_path()));
    }

    // Scopes of one process share no divergence.
    #[test]
    fn a_walk_refuses_only_the_divergence_it_is_given() {
        let repo_dir = tempfile::tempdir().expect("tempdir");
        let top = repo_dir.path().canonicalize().unwrap();
        let git = |args: &[&str]| {
            let status = Command::new("git")
                .arg("-C")
                .arg(&top)
                .args(args)
                .status()
                .unwrap();
            assert!(status.success(), "git {args:?}");
        };
        git(&["init", "-q"]);
        std::fs::write(top.join("a.ts"), "export const A = 1;\n").unwrap();
        git(&["add", "a.ts"]);
        std::fs::write(top.join("a.ts"), "export const A = 2;\n").unwrap();
        let staged = Divergence::of(&ScanMode::Staged, &top).unwrap();
        assert!(staged.is_some());
        assert!(walk(&top, staged.as_ref()).is_err());
        let (files, divergence) = discover(&ScanMode::All(top.clone())).unwrap();
        assert_eq!(files.len(), 1, "{files:?}");
        assert!(divergence.is_none());
    }

    #[test]
    fn absolute_resolves_dots_by_name() {
        let path = absolute(Path::new("/r/ws"), Path::new("./src/../build/gen.rs"));
        assert_eq!(path, PathBuf::from("/r/ws/build/gen.rs"));
        let path = absolute(Path::new("/r/ws"), Path::new("/c/clippy.toml"));
        assert_eq!(path, PathBuf::from("/c/clippy.toml"));
    }

    #[test]
    fn decision_files_are_known_by_name_wherever_they_sit() {
        for path in [
            "comply.toml",
            "a/b/.complyignore",
            "crates/x/clippy.toml",
            ".cargo/config.toml",
            "tools/.cargo/config",
            "web/tsconfig.app.json",
            "web/eslint.config.mjs",
            "web/src/env.d.ts",
        ] {
            assert!(is_decision_file(Path::new(path)), "{path}");
        }
        for path in [
            "src/lib.rs",
            ".cargo/registry/x.toml",
            "config.toml",
            "web/a.ts",
        ] {
            assert!(!is_decision_file(Path::new(path)), "{path}");
        }
    }

    fn lang_for(ext: &str) -> Language {
        classify(&PathBuf::from(format!("foo.{ext}")))
            .unwrap()
            .language
    }

    #[test]
    fn classify_routes_extension_to_language() {
        for ext in ["ts", "mts", "cts"] {
            assert_eq!(lang_for(ext), Language::TypeScript, "{ext}");
        }
        for ext in ["tsx", "jsx"] {
            assert_eq!(lang_for(ext), Language::Tsx, "{ext} → TSX grammar");
        }
        for ext in ["js", "mjs", "cjs"] {
            assert_eq!(lang_for(ext), Language::JavaScript, "{ext}");
        }
        assert_eq!(lang_for("rs"), Language::Rust);
    }

    #[test]
    fn javascript_source_covers_jsx_but_no_typescript_extension() {
        for ext in ["js", "mjs", "cjs", "jsx"] {
            assert!(
                is_javascript_source(&PathBuf::from(format!("foo.{ext}"))),
                "{ext} is JavaScript"
            );
        }
        for ext in ["ts", "mts", "cts", "tsx"] {
            assert!(
                !is_javascript_source(&PathBuf::from(format!("foo.{ext}"))),
                "{ext} is TypeScript"
            );
        }
        assert!(!is_javascript_source(&PathBuf::from("Makefile")));
    }

    /// `from_path` (LSP) and `classify` (scan) agree on every script extension.
    /// CommonJS ones included.
    #[test]
    fn from_path_matches_classify_for_every_script_extension() {
        for ext in ["ts", "mts", "cts", "tsx", "js", "mjs", "cjs", "jsx"] {
            let path = PathBuf::from(format!("foo.{ext}"));
            assert_eq!(Language::from_path(&path), Some(lang_for(ext)), "{ext}");
        }
    }

    #[test]
    fn classify_skips_unsupported_or_extensionless() {
        for ext in ["txt", "py"] {
            assert!(classify(&PathBuf::from(format!("foo.{ext}"))).is_none());
        }
        assert!(classify(&PathBuf::from("Makefile")).is_none());
    }

    #[test]
    fn classify_nginx_globs() {
        for path in [
            "apps/webapp/nginx.conf",
            "deploy/nginx/site.conf",
            "nginx/default.conf.template",
            "site.nginx",
        ] {
            let file = classify(&PathBuf::from(path)).unwrap();
            assert_eq!(file.language, Language::Nginx, "{path}");
        }
        for path in ["etc/app.conf", "foo.conf.template"] {
            assert!(classify(&PathBuf::from(path)).is_none(), "{path}");
        }
    }

    #[test]
    fn classify_markdown_files() {
        // `.md` / `.mdx` are indexed for their top-of-file ESM imports so a
        // component consumed only from a docs page is recorded as used.
        assert_eq!(lang_for("md"), Language::Markdown);
        assert_eq!(lang_for("mdx"), Language::Markdown);
    }

    #[test]
    fn classify_json_files() {
        assert_eq!(lang_for("json"), Language::Json);
        assert_eq!(lang_for("toml"), Language::Toml);
    }

    #[test]
    fn is_typescript_family_groups_correctly() {
        assert!(Language::TypeScript.is_typescript_family());
        assert!(Language::Tsx.is_typescript_family());
        assert!(Language::JavaScript.is_typescript_family());
        assert!(!Language::Rust.is_typescript_family());
    }

    #[test]
    fn parse_git_output_strict_utf8() {
        assert_eq!(parse_git_output(b"a.ts\0b.rs\0").unwrap().len(), 2);
        // Invalid UTF-8 byte sequence — must error, not corrupt silently.
        assert!(parse_git_output(&[0xFF, 0xFE, 0]).is_err());
    }

    // Git quotes these names, except under `-z`.
    #[test]
    fn parse_git_output_keeps_names_git_would_quote() {
        let files = parse_git_output("café.ts\0a\tb\"c\nd.rs\0".as_bytes()).unwrap();
        let paths: Vec<&Path> = files.iter().map(|file| file.path.as_path()).collect();
        assert_eq!(paths, [Path::new("café.ts"), Path::new("a\tb\"c\nd.rs")]);
    }

    fn walked_names(root: &Path) -> Vec<String> {
        walk_directory(root)
            .expect("walk")
            .0
            .into_iter()
            .map(|f| f.path.file_name().unwrap().to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn the_outermost_pruned_directory_holds_the_file() {
        let root = Path::new("/r");
        let file = Path::new("/r/third_party/x/node_modules/y.ts");
        assert_eq!(
            pruned_ancestor(root, file),
            Some(PathBuf::from("/r/third_party"))
        );
        let hidden = Path::new("/r/src/.cache/y.ts");
        assert_eq!(
            pruned_ancestor(root, hidden),
            Some(PathBuf::from("/r/src/.cache"))
        );
        assert_eq!(
            pruned_ancestor(root, Path::new("/r/.storybook/main.ts")),
            None
        );
        assert_eq!(pruned_ancestor(root, Path::new("/r/src/a.ts")), None);
    }

    #[test]
    fn walk_directory_honors_complyignore() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path();
        std::fs::write(root.join("kept.ts"), "x").unwrap();
        std::fs::write(root.join("skipped.ts"), "x").unwrap();
        std::fs::create_dir(root.join("nested")).unwrap();
        std::fs::write(root.join("nested/also-skipped.ts"), "x").unwrap();
        std::fs::write(root.join(".complyignore"), "skipped.ts\nnested/\n").unwrap();

        let names = walked_names(root);

        assert!(names.contains(&"kept.ts".to_string()));
        assert!(!names.contains(&"skipped.ts".to_string()));
        assert!(!names.contains(&"also-skipped.ts".to_string()));
    }

    #[test]
    fn git_modes_honor_complyignore() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let top = tmp.path().canonicalize().unwrap();
        std::fs::create_dir_all(top.join("skill/scripts")).unwrap();
        std::fs::create_dir_all(top.join("app/keep")).unwrap();
        std::fs::write(top.join(".complyignore"), "skill/\napp/*.ts\n").unwrap();
        std::fs::write(top.join("app/.complyignore"), "!kept.ts\n").unwrap();
        let listed = [
            "skill/scripts/live.js",
            "app/dropped.ts",
            "app/kept.ts",
            "app/keep/deep.ts",
        ]
        .map(|path| classify(Path::new(path)).unwrap());

        let kept: Vec<_> = drop_complyignored(listed.into(), &top, &top)
            .into_iter()
            .map(|file| file.path.to_string_lossy().into_owned())
            .collect();

        assert_eq!(kept, ["app/kept.ts", "app/keep/deep.ts"]);
    }

    #[test]
    fn git_modes_resolve_paths_from_a_subdirectory() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let top = tmp.path().canonicalize().unwrap();
        std::fs::create_dir_all(top.join("app/vendored")).unwrap();
        std::fs::write(top.join(".complyignore"), "app/vendored/\n").unwrap();
        let listed = ["vendored/a.js", "b.js"].map(|path| classify(Path::new(path)).unwrap());

        let kept: Vec<_> = drop_complyignored(listed.into(), &top.join("app"), &top)
            .into_iter()
            .map(|file| file.path.to_string_lossy().into_owned())
            .collect();

        assert_eq!(kept, ["b.js"]);
    }

    #[test]
    fn subdirectory_scan_honors_complyignore_above_it() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let top = tmp.path().canonicalize().unwrap();
        let init = Command::new("git")
            .arg("init")
            .arg("-q")
            .arg(&top)
            .status()
            .unwrap();
        assert!(init.success());
        std::fs::create_dir_all(top.join("app/vendored")).unwrap();
        std::fs::write(top.join("app/kept.ts"), "x").unwrap();
        std::fs::write(top.join("app/vendored/skipped.ts"), "x").unwrap();
        std::fs::write(top.join(".complyignore"), "app/vendored/\n").unwrap();

        let names: Vec<_> = discover(&ScanMode::All(top.join("app/vendored")))
            .expect("discover")
            .0
            .into_iter()
            .chain(
                discover(&ScanMode::All(top.join("app")))
                    .expect("discover")
                    .0,
            )
            .map(|f| f.path.file_name().unwrap().to_string_lossy().into_owned())
            .collect();

        assert_eq!(names, ["kept.ts"]);
    }

    #[test]
    fn walk_directory_honors_eslintignore_file() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path();
        std::fs::write(root.join("kept.ts"), "x").unwrap();
        std::fs::write(root.join("gen.ts"), "x").unwrap();
        std::fs::write(root.join(".eslintignore"), "gen.ts\n").unwrap();

        let names = walked_names(root);

        assert!(names.contains(&"kept.ts".to_string()));
        assert!(!names.contains(&"gen.ts".to_string()));
    }

    #[test]
    fn walk_directory_eslintignore_scopes_to_typescript_family() {
        // Issue #7657: `.eslintignore` (often a `.prettierignore` symlink) lists
        // non-JS globs like `*.rs` that ESLint/Prettier never process. Those must
        // not suppress Rust discovery, while TS globs — including files inside an
        // ignored directory — are still honored.
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path();
        std::fs::write(root.join("a.rs"), "fn main() {}").unwrap();
        std::fs::write(root.join("b.ts"), "x").unwrap();
        std::fs::write(root.join("ignored.ts"), "x").unwrap();
        std::fs::create_dir(root.join("generated")).unwrap();
        std::fs::write(root.join("generated/deep.ts"), "x").unwrap();
        std::fs::write(root.join("generated/keep.rs"), "fn main() {}").unwrap();
        std::fs::write(root.join(".eslintignore"), "*.rs\nignored.ts\ngenerated/\n").unwrap();

        let names = walked_names(root);

        assert!(
            names.contains(&"a.rs".to_string()),
            "a *.rs eslintignore glob must not suppress Rust, got: {names:?}"
        );
        assert!(names.contains(&"b.ts".to_string()));
        assert!(
            !names.contains(&"ignored.ts".to_string()),
            "a TS glob in .eslintignore must still exclude TS, got: {names:?}"
        );
        // A directory pattern must still exclude the TS files under it (the
        // matcher checks the file's ancestors, since the walker no longer prunes
        // the directory), but never the non-TS files.
        assert!(
            !names.contains(&"deep.ts".to_string()),
            "a TS file inside an eslintignore'd directory must still be excluded, got: {names:?}"
        );
        assert!(
            names.contains(&"keep.rs".to_string()),
            "a Rust file inside an eslintignore'd directory must not be suppressed, got: {names:?}"
        );
    }

    #[test]
    fn walk_directory_complyignore_stays_language_agnostic() {
        // `.complyignore` is comply's own ignore file — unlike ESLint's it is not
        // scoped to any language, so a `*.rs` line still suppresses Rust. Guards
        // against accidentally rescoping the wrong ignore file (issue #7657).
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path();
        std::fs::write(root.join("a.rs"), "fn main() {}").unwrap();
        std::fs::write(root.join("b.ts"), "x").unwrap();
        std::fs::write(root.join(".complyignore"), "*.rs\n").unwrap();

        let names = walked_names(root);

        assert!(
            !names.contains(&"a.rs".to_string()),
            ".complyignore must stay language-agnostic, got: {names:?}"
        );
        assert!(names.contains(&"b.ts".to_string()));
    }

    #[test]
    fn walk_directory_honors_flat_config_global_ignores() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path();
        std::fs::write(root.join("kept.ts"), "x").unwrap();
        std::fs::write(root.join("schema.gen.ts"), "x").unwrap();
        std::fs::write(
            root.join("eslint.config.mjs"),
            "export default [{ ignores: [\"**/*.gen.ts\"] }];\n",
        )
        .unwrap();

        let names = walked_names(root);

        assert!(names.contains(&"kept.ts".to_string()));
        assert!(!names.contains(&"schema.gen.ts".to_string()));
    }

    #[test]
    fn walk_directory_honors_eslintrc_ignore_patterns() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path();
        std::fs::write(root.join("kept.ts"), "x").unwrap();
        std::fs::create_dir(root.join("build")).unwrap();
        std::fs::write(root.join("build/out.ts"), "x").unwrap();
        std::fs::write(
            root.join(".eslintrc.json"),
            "{ \"ignorePatterns\": [\"build/\"] }",
        )
        .unwrap();

        let names = walked_names(root);

        assert!(names.contains(&"kept.ts".to_string()));
        assert!(!names.contains(&"out.ts".to_string()));
    }

    #[test]
    fn walk_directory_scans_known_config_dot_dirs() {
        // Issue #1769: `.storybook/` and `.vscode/` hold real ES imports; their
        // files must be discovered so those imports register as dependency use.
        // Issue #7058: `.vitepress/` is the VitePress docs-site config dir; its
        // build-time modules import from project source, so a `.vitepress/`
        // nested anywhere (e.g. `packages/.vitepress/`) must also be walked.
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path();
        std::fs::create_dir(root.join(".storybook")).unwrap();
        std::fs::write(
            root.join(".storybook/manager.ts"),
            "import { addons } from '@storybook/manager-api';\naddons.setConfig({});",
        )
        .unwrap();
        std::fs::create_dir(root.join(".vscode")).unwrap();
        std::fs::write(root.join(".vscode/tasks.ts"), "export const x = 1;").unwrap();
        std::fs::create_dir_all(root.join("packages/.vitepress/plugins")).unwrap();
        std::fs::write(
            root.join("packages/.vitepress/plugins/markdownTransform.ts"),
            "import { replacer } from '../../../scripts/utils';\nreplacer();",
        )
        .unwrap();

        let names = walked_names(root);

        assert!(
            names.contains(&"manager.ts".to_string()),
            ".storybook files must be walked, got: {names:?}"
        );
        assert!(
            names.contains(&"tasks.ts".to_string()),
            ".vscode files must be walked, got: {names:?}"
        );
        assert!(
            names.contains(&"markdownTransform.ts".to_string()),
            ".vitepress files must be walked, got: {names:?}"
        );
    }

    #[test]
    fn walk_directory_still_skips_other_hidden_dirs() {
        // Only the config allowlist is scanned; stray hidden dirs stay skipped.
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path();
        std::fs::write(root.join("kept.ts"), "x").unwrap();
        std::fs::create_dir(root.join(".cache")).unwrap();
        std::fs::write(root.join(".cache/gen.ts"), "x").unwrap();

        let names = walked_names(root);

        assert!(names.contains(&"kept.ts".to_string()));
        assert!(
            !names.contains(&"gen.ts".to_string()),
            "unlisted hidden dirs must stay skipped, got: {names:?}"
        );
    }

    #[test]
    fn walk_directory_skips_hidden_files_at_root() {
        // A hidden dotfile (`.eslintrc.json`) is not in a config dot-dir and
        // must remain unscanned even with the hidden filter disabled.
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path();
        std::fs::write(root.join("kept.ts"), "x").unwrap();
        std::fs::write(root.join(".hidden.ts"), "x").unwrap();

        let names = walked_names(root);

        assert!(names.contains(&"kept.ts".to_string()));
        assert!(
            !names.contains(&".hidden.ts".to_string()),
            "hidden files outside config dirs must stay skipped, got: {names:?}"
        );
    }

    #[test]
    fn walk_directory_honors_package_json_eslint_config() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path();
        std::fs::write(root.join("kept.ts"), "x").unwrap();
        std::fs::write(root.join("vendor.ts"), "x").unwrap();
        std::fs::write(
            root.join("package.json"),
            "{ \"eslintConfig\": { \"ignorePatterns\": [\"vendor.ts\"] } }",
        )
        .unwrap();

        let names = walked_names(root);

        assert!(names.contains(&"kept.ts".to_string()));
        assert!(!names.contains(&"vendor.ts".to_string()));
    }
}
