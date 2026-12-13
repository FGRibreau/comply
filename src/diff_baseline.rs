//! Old debt under `--diff-only`.
//!
//! Some kept findings have their anchor outside the diff.
//! Each is compared with the base revision.
//! It stays when new, or when its measure grew.

use anyhow::Result;
use rustc_hash::{FxHashMap, FxHashSet};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::sync::Arc;
use std::time::Duration;
use tree_sitter::Parser;
use wait_timeout::ChildExt;

use crate::changed_lines::{ChangedLines, diag_in_diff, normalise_path};
use crate::cli::ScanMode;
use crate::config::Config;
use crate::diagnostic::Diagnostic;
use crate::files::{Language, SourceFile};
use crate::parsing::parse_with_grammar;
use crate::project::ProjectCtx;
use crate::project::import_index::ImportedSymbol;

/// Longest wait for one `git` call.
const GIT_TIMEOUT: Duration = Duration::from_secs(10);
/// Largest base file read, in bytes.
const MAX_BASE_BYTES: usize = 8 * 1024 * 1024;
/// Largest `git` error text kept, in bytes.
const MAX_ERROR_BYTES: usize = 4096;

/// How a finding is compared with the base.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Family {
    /// The message's first number measures the block.
    Measure,
    /// Same, for a finding on the whole file.
    FileMeasure,
    /// The finding is there or not, without a measure.
    Presence,
    /// The block copies another one, named in the message.
    Copy,
    /// The module's importers: one more is worse.
    FanIn,
}

/// Families of the rules compared with the base.
/// A rule absent here keeps its findings unchanged.
pub(crate) const FAMILIES: &[(&str, Family)] = &[
    ("cognitive-complexity", Family::Measure),
    ("cyclomatic-complexity", Family::Measure),
    ("halstead-complexity", Family::Measure),
    ("max-params", Family::Measure),
    ("nested-control-flow", Family::Measure),
    ("too-many-break-or-continue", Family::Measure),
    ("max-call-chain-depth", Family::Measure),
    ("ts-no-large-string-union", Family::Measure),
    ("prisma-no-nested-include-depth", Family::Measure),
    ("comment-max-words", Family::Measure),
    ("comment-max-block-words", Family::Measure),
    ("rust-no-large-tuple-return", Family::Measure),
    ("playwright-max-expects", Family::Measure),
    ("playwright-max-nested-describe", Family::Measure),
    ("no-large-snapshots", Family::Measure),
    ("react-no-giant-component", Family::Measure),
    ("react-prefer-use-reducer", Family::Measure),
    ("template-indent", Family::Measure),
    ("use-type-alias", Family::Measure),
    ("god-object-field-count", Family::Measure),
    ("file-size-limit", Family::FileMeasure),
    ("prefer-early-return", Family::Presence),
    ("prefer-switch-over-chained-if", Family::Presence),
    ("no-small-switch", Family::Presence),
    ("data-clumps", Family::Presence),
    ("intermediate-variables", Family::Presence),
    ("no-identical-functions", Family::Presence),
    ("react-no-chained-filter-map-reduce", Family::Presence),
    ("expression-complexity", Family::Presence),
    ("rust-loop-collect-into-existing-vec", Family::Presence),
    ("react-refresh-only-export-components", Family::Presence),
    ("ui-no-display-none-exit", Family::Presence),
    ("ui-tabular-nums-on-data", Family::Presence),
    ("ui-text-balance-headings", Family::Presence),
    ("no-abusive-eslint-disable", Family::Presence),
    ("ui-antialiased-on-root", Family::Presence),
    ("workaround-reference", Family::Presence),
    ("sql-singular-table-names", Family::Presence),
    ("require-hook", Family::Presence),
    ("sql-fk-naming-convention", Family::Presence),
    ("css-font-family-quotes", Family::Presence),
    ("no-one-iteration-loop", Family::Presence),
    ("rust-string-push-str-format", Family::Presence),
    ("banned-comment-phrases", Family::Presence),
    ("sql-no-drop-column-without-expand", Family::Presence),
    ("newline-after-import", Family::Presence),
    ("avoid-importing-barrel-files", Family::Presence),
    ("perf-font-face-display-swap", Family::Presence),
    ("no-duplicated-branches", Family::Presence),
    ("axum-cors-regex-unanchored", Family::Presence),
    ("rust-const-for-static-no-interior-mut", Family::Presence),
    ("rust-no-allow-without-reason", Family::Presence),
    ("rust-select-in-loop-unpinned", Family::Presence),
    ("rust-unsafe-ffi-isolation", Family::Presence),
    ("sql-no-now-in-transaction", Family::Presence),
    ("css-no-empty-block", Family::Presence),
    ("use-vue-valid-template-root", Family::Presence),
    ("a11y-alt-text", Family::Presence),
    ("require-readable-spacing", Family::Presence),
    ("k8s-dangling-hpa", Family::Presence),
    ("k8s-dangling-network-policy", Family::Presence),
    ("k8s-dangling-network-policy-peer", Family::Presence),
    ("k8s-disallow-privilege-escalation", Family::Presence),
    ("k8s-dnsconfig-options", Family::Presence),
    ("k8s-env-value-from-resolves", Family::Presence),
    ("k8s-mismatching-selector", Family::Presence),
    ("k8s-no-docker-sock-mount", Family::Presence),
    ("k8s-no-plaintext-secret-in-git", Family::Presence),
    ("k8s-no-sensitive-host-mounts", Family::Presence),
    ("k8s-no-writable-host-mount", Family::Presence),
    ("k8s-priority-class-name", Family::Presence),
    ("k8s-rbac-no-create-pods", Family::Presence),
    ("k8s-rbac-no-secret-access", Family::Presence),
    ("k8s-rbac-no-wildcard-resources", Family::Presence),
    ("k8s-rbac-no-wildcard-verbs", Family::Presence),
    ("k8s-require-drop-all-caps", Family::Presence),
    ("k8s-require-liveness-probe", Family::Presence),
    ("k8s-require-network-policy", Family::Presence),
    ("k8s-require-pod-disruption-budget", Family::Presence),
    ("k8s-require-read-only-root", Family::Presence),
    ("k8s-require-readiness-probe", Family::Presence),
    ("k8s-require-resource-limits", Family::Presence),
    ("k8s-require-resource-requests", Family::Presence),
    ("k8s-require-run-as-non-root", Family::Presence),
    ("k8s-require-standard-labels", Family::Presence),
    ("k8s-rolling-update-zero-unavailable", Family::Presence),
    (crate::clone_detection::RULE_ID, Family::Copy),
    (crate::comment_duplicate_detection::RULE_ID, Family::Copy),
    (crate::function_duplicate_detection::RULE_ID, Family::Copy),
    ("god-module", Family::FanIn),
];

/// The family of `rule_id`, if it has one.
pub(crate) fn family(rule_id: &str) -> Option<Family> {
    FAMILIES
        .iter()
        .find(|(id, _)| *id == rule_id)
        .map(|(_, family)| *family)
}

/// A base file that `--diff-only` needs but cannot read.
#[derive(Debug, thiserror::Error)]
#[error("--diff-only cannot read {path} at {rev}: {cause}")]
pub struct BaseUnreadable {
    path: String,
    rev: String,
    cause: String,
}

/// The diff's paths, and the base revision to read.
pub struct Scope<'a> {
    pub mode: &'a ScanMode,
    pub changed: &'a ChangedLines,
    /// Repository root; finding paths are relative to it.
    pub root: &'a Path,
    pub config: &'a Config,
    pub project: &'a ProjectCtx,
}

/// Drops from `kept` the candidates that old debt explains.
/// Returns the number of `git` calls: none without candidates.
pub fn drop_old_debt(kept: &mut Vec<Diagnostic>, scope: &Scope<'_>) -> Result<usize> {
    let is_candidate =
        |d: &Diagnostic| family(d.rule_id.as_ref()).is_some() && !diag_in_diff(d, scope.changed);
    if !kept.iter().any(is_candidate) {
        return Ok(0);
    }
    let mut base = Base::new(scope);
    let mut stays = Vec::with_capacity(kept.len());
    for d in kept.iter() {
        stays.push(!is_candidate(d) || base.reports(d)?);
    }
    let mut stays = stays.into_iter();
    kept.retain(|_| stays.next().unwrap_or(true));
    Ok(base.git_calls)
}

/// The base revision's files, each read once.
struct Base<'s> {
    scope: &'s Scope<'s>,
    /// Head path to base path, `None` for an added file.
    renames: Option<FxHashMap<PathBuf, Option<PathBuf>>>,
    sources: FxHashMap<PathBuf, Option<Arc<str>>>,
    hunks: FxHashMap<PathBuf, Arc<Vec<Hunk>>>,
    findings: FxHashMap<(PathBuf, Side), Arc<Vec<Diagnostic>>>,
    git_calls: usize,
}

/// The revision a linted text comes from.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Side {
    Base,
    Head,
}

impl<'s> Base<'s> {
    fn new(scope: &'s Scope<'s>) -> Self {
        Self {
            scope,
            renames: None,
            sources: FxHashMap::default(),
            hunks: FxHashMap::default(),
            findings: FxHashMap::default(),
            git_calls: 0,
        }
    }

    /// True when `cand` is new, or worse than its base.
    fn reports(&mut self, cand: &Diagnostic) -> Result<bool> {
        match family(cand.rule_id.as_ref()) {
            Some(Family::Copy) => Ok(self.copy_is_new(cand)? && self.copy_outgrew_its_base(cand)?),
            Some(Family::FanIn) => self.fan_in_grew(cand),
            Some(Family::Measure) => Ok(
                self.is_new_or_grew(cand, Family::Measure)? && self.grew_in_its_element(cand)?
            ),
            Some(family) => self.is_new_or_grew(cand, family),
            None => Ok(true),
        }
    }

    /// True unless the base holds the same finding, as large.
    /// Hunks give the base line of the anchor.
    fn is_new_or_grew(&mut self, cand: &Diagnostic, family: Family) -> Result<bool> {
        let path: &Path = cand.path.as_ref();
        let Some(head_source) = read_head(&self.scope.root.join(path)) else {
            return Ok(true);
        };
        let Some(base_source) = self.source(path)? else {
            return Ok(true);
        };
        let line = base_line(&self.hunks(path)?, cand.line);
        let base = self.findings_of(path, &base_source, Side::Base);
        let old = base.iter().find(|old| is_base_of(family, cand, old, line));
        Ok(new_or_grew(family, cand, &head_source, old, &base_source))
    }

    /// Pairs `cand` with the one base finding of its element.
    /// False when alone on both sides and not grown.
    /// So a moved anchor keeps its base pair.
    fn grew_in_its_element(&mut self, cand: &Diagnostic) -> Result<bool> {
        let path: &Path = cand.path.as_ref();
        let (Some(head), Some(base)) = (read_head(&self.scope.root.join(path)), self.source(path)?)
        else {
            return Ok(true);
        };
        let Some(Some(element)) = elements_of(path, &head, &[cand]).pop() else {
            return Ok(true);
        };
        let head_findings = self.findings_of(path, &head, Side::Head);
        let base_findings = self.findings_of(path, &base, Side::Base);
        let rule = (cand.rule_id.as_ref(), element.as_str());
        Ok(grew_in(
            cand,
            &in_element(&head_findings, (path, &head), rule),
            &in_element(&base_findings, (path, &base), rule),
        ))
    }

    /// True when the module gained importers since the base.
    /// Base fan-in: head, less added importers, plus removed ones.
    fn fan_in_grew(&mut self, cand: &Diagnostic) -> Result<bool> {
        let path: &Path = cand.path.as_ref();
        if self.source(path)?.is_none() {
            return Ok(true);
        }
        let index = self.scope.project.import_index();
        let module = index.canonical(&self.scope.root.join(path));
        let root = std::fs::canonicalize(self.scope.root)
            .unwrap_or_else(|_| self.scope.root.to_path_buf());
        let imports_module = |imports: &[ImportedSymbol]| {
            imports
                .iter()
                .any(|import| import.source_path.as_deref() == Some(module.as_path()))
        };
        let (mut added, mut removed) = (0_usize, 0_usize);
        for (now, before) in self.changed_files()? {
            let is_importer = imports_module(index.get_imports(&root.join(&now)));
            // Base text resolves at its old path, against head files.
            let was_importer = match (before, self.source(&now)?) {
                (Some(old), Some(text)) => {
                    imports_module(&index.imports_of(&root.join(old), &text))
                }
                (None, _) | (Some(_), None) => false,
            };
            match (is_importer, was_importer) {
                (true, false) => added = added.saturating_add(1),
                (false, true) => removed = removed.saturating_add(1),
                (true, true) | (false, false) => {}
            }
        }
        let head = index.importer_count(&module);
        let base = head.saturating_sub(added).saturating_add(removed);
        Ok(head > base)
    }

    /// Each file the diff changes, with its base path.
    /// A deleted file keeps its path. An added one has none.
    fn changed_files(&mut self) -> Result<Vec<(PathBuf, Option<PathBuf>)>> {
        Ok(self.renames()?.clone().into_iter().collect())
    }

    /// True unless the base held both copies of the block.
    /// The other copy is read where the message points.
    fn copy_is_new(&mut self, cand: &Diagnostic) -> Result<bool> {
        let Some(head_source) = read_head(&self.scope.root.join(&cand.path)) else {
            return Ok(true);
        };
        let Some((partner, partner_line)) = partner(&cand.message) else {
            return Ok(true);
        };
        let partner = normalise_path(Path::new(partner), self.scope.root);
        let path: &Path = cand.path.as_ref();
        let Some(mine) = self.source(path)? else {
            return Ok(true);
        };
        let needle = copied_text(cand, &head_source);
        let same_file = partner == path;
        let (theirs, their_head) = if same_file {
            (Arc::clone(&mine), Some(head_source))
        } else {
            let Some(theirs) = self.source(&partner)? else {
                return Ok(true);
            };
            (theirs, read_head(&self.scope.root.join(&partner)))
        };
        // A renamed copy differs from the needle.
        let other = their_head.map_or_else(
            || needle.clone(),
            |text| needle.at_line(&text, partner_line),
        );
        let mine_count = needle.count_in(&mine);
        if same_file && other == needle {
            return Ok(mine_count < 2);
        }
        Ok(mine_count == 0 || other.count_in(&theirs) == 0)
    }

    /// False when the paired base copies were as large.
    /// So copies edited alike keep their old size.
    /// Each rule reads the base copies as its detector does.
    fn copy_outgrew_its_base(&mut self, cand: &Diagnostic) -> Result<bool> {
        let path: &Path = cand.path.as_ref();
        let (Some(head), Some((partner, partner_line))) = (
            read_head(&self.scope.root.join(path)),
            partner(&cand.message),
        ) else {
            return Ok(true);
        };
        let partner = normalise_path(Path::new(partner), self.scope.root);
        // A changed anchor line has no base line.
        let changed = self.scope.changed.get(&partner);
        if changed.is_some_and(|lines| lines.contains(&partner_line)) {
            return Ok(true);
        }
        let (Some(mine), Some(theirs)) = (self.source(path)?, self.source(&partner)?) else {
            return Ok(true);
        };
        let mine = BaseCopy {
            file: path,
            source: &mine,
            line: base_line(&self.hunks(path)?, cand.line),
        };
        let theirs = BaseCopy {
            file: &partner,
            source: &theirs,
            line: base_line(&self.hunks(&partner)?, partner_line),
        };
        let size = first_number(&cand.message).and_then(|n| n.parse::<usize>().ok());
        let as_large = match cand.rule_id.as_ref() {
            crate::clone_detection::RULE_ID => size.is_some_and(|lines| {
                clone_as_long(lines, span_column(cand, &head), &mine, &theirs)
            }),
            crate::comment_duplicate_detection::RULE_ID => {
                size.is_some_and(|words| comment_as_long(words, &mine, &theirs))
            }
            crate::function_duplicate_detection::RULE_ID => {
                function_was_copied(&mine, &theirs, self.scope)
            }
            _ => false,
        };
        Ok(!as_large)
    }

    /// The base text of the file now at `path`.
    /// `None` when the base has no such file.
    fn source(&mut self, path: &Path) -> Result<Option<Arc<str>>> {
        if let Some(cached) = self.sources.get(path) {
            return Ok(cached.clone());
        }
        let read = match self.base_path(path)? {
            Some(old) => self.read(&old)?.map(Arc::from),
            None => None,
        };
        self.sources.insert(path.to_path_buf(), read.clone());
        Ok(read)
    }

    /// The path the file at `path` had in the base.
    /// `None` when the diff adds it.
    fn base_path(&mut self, path: &Path) -> Result<Option<PathBuf>> {
        Ok(match self.renames()?.get(path) {
            Some(old) => old.clone(),
            None => Some(path.to_path_buf()),
        })
    }

    /// The diff's files: each head path to its base path.
    /// Listed by `git` once.
    fn renames(&mut self) -> Result<&FxHashMap<PathBuf, Option<PathBuf>>> {
        if self.renames.is_none() {
            let listing = self.git(&diff_args(self.scope.mode, &["--name-status", "-z"]))?;
            self.renames = Some(parse_renames(&listing));
        }
        Ok(self.renames.get_or_insert_default())
    }

    /// The diff's hunks of the file at `path`, read once.
    fn hunks(&mut self, path: &Path) -> Result<Arc<Vec<Hunk>>> {
        if let Some(cached) = self.hunks.get(path) {
            return Ok(Arc::clone(cached));
        }
        let mut args = diff_args(self.scope.mode, &["--unified=0", "--no-color"]);
        args.push("--".into());
        args.push(path.to_string_lossy().into_owned());
        if let Some(old) = self.base_path(path)?.filter(|old| old != path) {
            args.push(old.to_string_lossy().into_owned());
        }
        let hunks = Arc::new(parse_hunks(&self.git(&args)?));
        self.hunks.insert(path.to_path_buf(), Arc::clone(&hunks));
        Ok(hunks)
    }

    /// Reads `path` at the base revision.
    /// `None` when that revision has no such path.
    fn read(&mut self, path: &Path) -> Result<Option<String>> {
        let rev = base_rev(self.scope.mode);
        let unreadable = |cause: String| BaseUnreadable {
            path: path.display().to_string(),
            rev: if rev.is_empty() {
                "the index".to_owned()
            } else {
                rev.clone()
            },
            cause,
        };
        let Some(name) = path.to_str() else {
            return Err(unreadable("path is not UTF-8".to_owned()).into());
        };
        let spec = format!("{rev}:{name}");
        self.git_calls = self.git_calls.saturating_add(1);
        let shown = run_bounded(
            Command::new("git")
                .args(["show", &spec])
                .current_dir(self.scope.root),
            GIT_TIMEOUT,
            MAX_BASE_BYTES,
        )
        .map_err(|failure| unreadable(failure.to_string()))?;
        if !shown.status.success() {
            if !self.exists(&spec) {
                return Ok(None);
            }
            return Err(
                unreadable(String::from_utf8_lossy(&shown.stderr).trim().to_owned()).into(),
            );
        }
        let text = String::from_utf8(shown.stdout)
            .map_err(|_| unreadable("content is not UTF-8".to_owned()))?;
        Ok(Some(text))
    }

    /// True when `spec` names an object git holds.
    fn exists(&mut self, spec: &str) -> bool {
        self.git_calls = self.git_calls.saturating_add(1);
        run_bounded(
            Command::new("git")
                .args(["cat-file", "-e", spec])
                .current_dir(self.scope.root),
            GIT_TIMEOUT,
            MAX_ERROR_BYTES,
        )
        .is_ok_and(|out| out.status.success())
    }

    /// Runs git at the root, bounded in time and size.
    fn git(&mut self, args: &[String]) -> Result<Vec<u8>> {
        self.git_calls = self.git_calls.saturating_add(1);
        let failed = |cause: String| BaseUnreadable {
            path: "the diff".to_owned(),
            rev: base_rev(self.scope.mode),
            cause,
        };
        let out = run_bounded(
            Command::new("git").args(args).current_dir(self.scope.root),
            GIT_TIMEOUT,
            MAX_BASE_BYTES,
        )
        .map_err(|failure| failed(failure.to_string()))?;
        if !out.status.success() {
            return Err(failed(String::from_utf8_lossy(&out.stderr).trim().to_owned()).into());
        }
        Ok(out.stdout)
    }

    /// The findings in the `side` text of `path`.
    fn findings_of(&mut self, path: &Path, source: &str, side: Side) -> Arc<Vec<Diagnostic>> {
        let scope = self.scope;
        let all = self
            .findings
            .entry((path.to_path_buf(), side))
            .or_insert_with(|| Arc::new(lint_text(&scope.root.join(path), source, scope)));
        Arc::clone(all)
    }
}

/// Lints a text of `file` in the head's scope.
/// Only rules judged by their base finding run.
fn lint_text(file: &Path, source: &str, scope: &Scope<'_>) -> Vec<Diagnostic> {
    let Some(language) = Language::from_path(file) else {
        return Vec::new();
    };
    let mut defs = crate::rules::all_rule_defs();
    defs.retain(|def| {
        matches!(
            family(def.meta.id),
            Some(Family::Measure | Family::FileMeasure | Family::Presence)
        )
    });
    let ids: FxHashSet<&str> = defs.iter().map(|def| def.meta.id).collect();
    let dispatch = crate::engine::LangDispatch::build(&defs, language, scope.project, scope.config);
    let found = crate::engine::lint_in_memory_with_dispatch(
        file,
        language,
        source,
        scope.config,
        &dispatch,
        Some(scope.project),
    );
    let mut kept = crate::ignore_comments::apply_suppressions(found, file, source);
    kept.retain(|d| ids.contains(d.rule_id.as_ref()));
    kept
}

/// The head text of a file.
/// `None` makes its candidates stay.
fn read_head(file: &Path) -> Option<String> {
    std::fs::read_to_string(file).ok()
}

/// The revision the base side is read at.
/// Empty means the index.
fn base_rev(mode: &ScanMode) -> String {
    match mode {
        ScanMode::All(_) | ScanMode::WorkingTree => String::new(),
        ScanMode::Staged => "HEAD".to_owned(),
        ScanMode::LastCommit => "HEAD~1".to_owned(),
        ScanMode::Commit(sha) => format!("{sha}^"),
        ScanMode::Range(from, _) => from.clone(),
    }
}

/// `git` arguments for the diff of `mode`, renames found.
/// `options` select the output form.
fn diff_args(mode: &ScanMode, options: &[&str]) -> Vec<String> {
    let (command, revs): (&str, Vec<String>) = match mode {
        ScanMode::Commit(sha) => ("show", vec!["--pretty=format:".into(), sha.clone()]),
        ScanMode::Staged => ("diff", vec!["--cached".into()]),
        ScanMode::LastCommit => ("diff", vec!["HEAD~1".into(), "HEAD".into()]),
        ScanMode::Range(from, to) => ("diff", vec![from.clone(), to.clone()]),
        ScanMode::All(_) | ScanMode::WorkingTree => ("diff", Vec::new()),
    };
    let mut args = vec![command.to_owned(), "-M".to_owned()];
    args.extend(options.iter().map(|option| (*option).to_owned()));
    args.extend(revs);
    args
}

/// Reads `--name-status -z` output.
/// Maps each new path to its old one.
/// An added path maps to `None`.
fn parse_renames(listing: &[u8]) -> FxHashMap<PathBuf, Option<PathBuf>> {
    let mut fields = listing
        .split(|&byte| byte == 0)
        .map(|field| PathBuf::from(String::from_utf8_lossy(field).into_owned()));
    let mut map = FxHashMap::default();
    while let Some(status) = fields.next() {
        let status = status.to_string_lossy().into_owned();
        let Some(first) = fields.next() else {
            break;
        };
        if status.starts_with('R') || status.starts_with('C') {
            if let Some(new) = fields.next() {
                map.insert(new, Some(first));
            }
        } else if status.starts_with('A') {
            map.insert(first, None);
        } else {
            map.insert(first.clone(), Some(first));
        }
    }
    map
}

/// One hunk of a `--unified=0` diff.
/// Each side is a start line and a line count.
#[derive(Debug, PartialEq, Eq)]
struct Hunk {
    old: (usize, usize),
    new: (usize, usize),
}

/// Reads the `@@ -a,b +c,d @@` headers of a diff.
fn parse_hunks(diff: &[u8]) -> Vec<Hunk> {
    let side = |text: &str| -> Option<(usize, usize)> {
        let (start, count) = text.split_once(',').unwrap_or((text, "1"));
        Some((start.parse().ok()?, count.parse().ok()?))
    };
    diff.split(|&byte| byte == b'\n')
        .filter_map(|line| line.strip_prefix(b"@@ -"))
        .filter_map(|rest| {
            let mut sides = std::str::from_utf8(rest).ok()?.split(' ');
            let old = side(sides.next()?)?;
            let new = side(sides.next()?.strip_prefix('+')?)?;
            Some(Hunk { old, new })
        })
        .collect()
}

/// The last line a hunk side covers.
/// An empty side gives the line it follows.
fn side_end((start, count): (usize, usize)) -> usize {
    match count {
        0 => start,
        _ => start.saturating_add(count).saturating_sub(1),
    }
}

/// The base line of head `line`, which no hunk changed.
/// The last hunk above it gives the offset between sides.
fn base_line(hunks: &[Hunk], line: usize) -> usize {
    match hunks.iter().rfind(|hunk| side_end(hunk.new) < line) {
        Some(hunk) => line
            .saturating_sub(side_end(hunk.new))
            .saturating_add(side_end(hunk.old)),
        None => line,
    }
}

/// A child's exit status and captured streams.
struct Bounded {
    status: ExitStatus,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}

/// Why a bounded call gave no output.
#[derive(Debug, thiserror::Error)]
enum CallFailure {
    #[error("cannot run git: {0}")]
    Io(#[from] std::io::Error),
    #[error("no answer within {0} s")]
    Timeout(u64),
    #[error("larger than {0} bytes")]
    TooLarge(usize),
}

/// Runs `command` for at most `timeout`.
/// A timeout, or output past `cap` bytes, is an error.
fn run_bounded(
    command: &mut Command,
    timeout: Duration,
    cap: usize,
) -> Result<Bounded, CallFailure> {
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let out_reader = std::thread::spawn(move || read_capped(stdout, cap));
    let err_reader = std::thread::spawn(move || read_capped(stderr, MAX_ERROR_BYTES));
    let Some(status) = child.wait_timeout(timeout)? else {
        // Killing the child closes its pipes, which ends both readers.
        child.kill()?;
        child.wait()?;
        return Err(CallFailure::Timeout(timeout.as_secs()));
    };
    let stdout = out_reader.join().unwrap_or_default();
    let stderr = err_reader.join().unwrap_or_default();
    if stdout.len() > cap {
        return Err(CallFailure::TooLarge(cap));
    }
    Ok(Bounded {
        status,
        stdout,
        stderr,
    })
}

/// Keeps at most `cap + 1` bytes of `pipe`.
/// The rest is drained, so the child never blocks.
fn read_capped(pipe: Option<impl Read>, cap: usize) -> Vec<u8> {
    let mut buf = Vec::new();
    let Some(mut pipe) = pipe else {
        return buf;
    };
    let limit = u64::try_from(cap.saturating_add(1)).unwrap_or(u64::MAX);
    if pipe.by_ref().take(limit).read_to_end(&mut buf).is_ok() {
        // The rest is discarded: only its end matters.
        std::io::copy(&mut pipe, &mut std::io::sink()).ok();
    }
    buf
}

/// True when `old` is `cand`'s finding in the base.
/// `line` is the base line of `cand`'s anchor.
/// A whole-file finding matches by rule alone.
fn is_base_of(family: Family, cand: &Diagnostic, old: &Diagnostic, line: usize) -> bool {
    let same_place = old.line == line && old.column == cand.column;
    old.rule_id == cand.rule_id && (family == Family::FileMeasure || same_place)
}

/// True when `cand` is new, or outgrew `old`.
/// Another key means another block: the finding is new.
fn new_or_grew(
    family: Family,
    cand: &Diagnostic,
    head: &str,
    old: Option<&Diagnostic>,
    base: &str,
) -> bool {
    old.is_none_or(|old| match family {
        Family::FileMeasure => grew(cand, old),
        Family::Presence => key(cand, head) != key(old, base),
        Family::Measure | Family::Copy | Family::FanIn => {
            key(cand, head) != key(old, base) || grew(cand, old)
        }
    })
}

/// Tokens of the span's first non-empty line.
fn key<'t>(diag: &Diagnostic, source: &'t str) -> Option<Vec<&'t str>> {
    let (offset, len) = diag.span?;
    let text = source.get(offset..offset.saturating_add(len))?;
    text.lines()
        .map(|line| line.split_whitespace().collect::<Vec<_>>())
        .find(|tokens| !tokens.is_empty())
}

/// True when the head measure beats the base one.
/// A message without a measure counts as grown.
fn grew(now: &Diagnostic, before: &Diagnostic) -> bool {
    match (measure(&now.message), measure(&before.message)) {
        (Some(now), Some(before)) => now > before,
        _ => true,
    }
}

/// The message's first number, decimals included.
pub(crate) fn measure(message: &str) -> Option<f64> {
    first_number(message)?.parse().ok()
}

/// The first number of `message`, outside backtick code.
/// A digit inside a word, like `f2`, starts none.
fn first_number(message: &str) -> Option<&str> {
    let mut in_code = false;
    let mut previous = ' ';
    for (at, c) in message.char_indices() {
        let in_word = previous.is_alphanumeric() || previous == '_';
        let starts_number = c.is_ascii_digit() && !in_word;
        if c == '`' {
            in_code = !in_code;
        } else if starts_number && !in_code {
            let rest = message.get(at..)?;
            let end = number_end(rest);
            return rest.get(..end);
        }
        previous = c;
    }
    None
}

/// Byte length of the number at the start of `text`.
fn number_end(text: &str) -> usize {
    let digits = |s: &str| s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len());
    let whole = digits(text);
    let Some(after) = text.get(whole..).and_then(|rest| rest.strip_prefix('.')) else {
        return whole;
    };
    match digits(after) {
        0 => whole,
        decimals => whole.saturating_add(1).saturating_add(decimals),
    }
}

/// The other copy's path and line.
/// Both come from "in `PATH` at line N".
fn partner(message: &str) -> Option<(&str, usize)> {
    let end = message.rfind("` at line ")?;
    let start = message
        .get(..end)?
        .rfind("in `")?
        .saturating_add("in `".len());
    let after = message.get(end.saturating_add("` at line ".len())..)?;
    let digits = after
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(after.len());
    let line = after.get(..digits)?.parse().ok()?;
    Some((message.get(start..end)?, line))
}

/// The copied part of a block.
#[derive(Clone, PartialEq, Debug)]
enum Needle {
    /// Code: the span's tokens, split at whitespace.
    Code(Vec<String>),
    /// A comment: its opening words, as the message counts them.
    Words(Vec<String>),
}

impl Needle {
    /// How many times the copied part appears in `source`.
    fn count_in(&self, source: &str) -> usize {
        match self {
            Self::Code(tokens) => {
                let all: Vec<&str> = source.split_whitespace().collect();
                let tokens: Vec<&str> = tokens.iter().map(String::as_str).collect();
                runs_of(&tokens, &all)
            }
            Self::Words(words) => runs_of(words, &words_of(source)),
        }
    }

    /// The same copy, read in `source` from `line` on.
    /// A comment copy shares its opening words verbatim.
    fn at_line(&self, source: &str, line: usize) -> Self {
        match self {
            Self::Code(tokens) => {
                let rest = source.lines().skip(line.saturating_sub(1));
                let words = rest.flat_map(str::split_whitespace).take(tokens.len());
                Self::Code(words.map(str::to_owned).collect())
            }
            Self::Words(words) => Self::Words(words.clone()),
        }
    }
}

/// How many times `needle` runs, whole, inside `all`.
fn runs_of<T: PartialEq>(needle: &[T], all: &[T]) -> usize {
    if needle.is_empty() {
        return 0;
    }
    all.windows(needle.len())
        .filter(|run| *run == needle)
        .count()
}

/// The part of `cand`'s block that the copy shares.
fn copied_text(cand: &Diagnostic, source: &str) -> Needle {
    let text = cand
        .span
        .and_then(|(offset, len)| source.get(offset..offset.saturating_add(len)))
        .unwrap_or_default();
    if cand.rule_id != crate::comment_duplicate_detection::RULE_ID {
        return Needle::Code(text.split_whitespace().map(str::to_owned).collect());
    }
    let shared = first_number(&cand.message)
        .and_then(|n| n.parse().ok())
        .unwrap_or(0);
    Needle::Words(words_of(text).into_iter().take(shared).collect())
}

/// Byte column of the span start, in its line.
fn span_column(cand: &Diagnostic, source: &str) -> usize {
    let Some((offset, _)) = cand.span else {
        return 0;
    };
    let before = source.get(..offset).unwrap_or_default();
    offset.saturating_sub(before.rfind('\n').map_or(0, |at| at.saturating_add(1)))
}

/// One base copy: its head path, base text and line.
struct BaseCopy<'t> {
    file: &'t Path,
    source: &'t str,
    line: usize,
}

/// True when the base copies shared `lines` lines.
/// Both are read as the detector's tokens, comments aside.
/// Mine starts at byte `column`, as its head span does.
fn clone_as_long(lines: usize, column: usize, mine: &BaseCopy<'_>, theirs: &BaseCopy<'_>) -> bool {
    let tokens = |copy: &BaseCopy<'_>, column| {
        let language = Language::from_path(copy.file)?;
        crate::clone_detection::tokens::tokens_at(language, copy.source, copy.line, column)
    };
    let (Some(copy), Some(other)) = (tokens(mine, column), tokens(theirs, 0)) else {
        return false;
    };
    let end = mine.line.saturating_add(lines);
    let copy: Vec<(u64, usize)> = copy.into_iter().take_while(|&(_, at)| at < end).collect();
    let starts = other
        .iter()
        .take_while(|&&(_, at)| at == theirs.line)
        .count();
    shared_lines(&copy, &other, starts) >= lines
}

/// True when the base comments opened alike on `words` words.
fn comment_as_long(words: usize, mine: &BaseCopy<'_>, theirs: &BaseCopy<'_>) -> bool {
    let opening = |copy: &BaseCopy<'_>| {
        let language = Language::from_path(copy.file)?;
        crate::comment_duplicate_detection::groups::words_at(language, copy.source, copy.line)
    };
    let (Some(mine), Some(theirs)) = (opening(mine), opening(theirs)) else {
        return false;
    };
    mine.iter().zip(&theirs).take_while(|(a, b)| a == b).count() >= words
}

/// True when the base functions were copies, renamed or not.
fn function_was_copied(mine: &BaseCopy<'_>, theirs: &BaseCopy<'_>, scope: &Scope<'_>) -> bool {
    let key = |copy: &BaseCopy<'_>| {
        let file = SourceFile {
            path: scope.root.join(copy.file),
            language: Language::from_path(copy.file)?,
        };
        crate::function_duplicate_detection::copy_key_at(
            &file,
            copy.source,
            copy.line,
            scope.config,
        )
    };
    key(mine).is_some_and(|mine| key(theirs) == Some(mine))
}

/// Named elements that pair a finding whose anchor moved.
/// Each kind comes with the field that holds its name.
const NAMED_ELEMENTS: &[(&str, &str)] = &[
    ("function_item", "name"),
    ("impl_item", "type"),
    ("trait_item", "name"),
    ("struct_item", "name"),
    ("enum_item", "name"),
    ("mod_item", "name"),
    ("function_declaration", "name"),
    ("generator_function_declaration", "name"),
    ("method_definition", "name"),
    ("class_declaration", "name"),
    ("abstract_class_declaration", "name"),
    ("variable_declarator", "name"),
];

/// The named element around each finding's span start.
/// `None` without a span, a grammar or an element.
fn elements_of(file: &Path, source: &str, findings: &[&Diagnostic]) -> Vec<Option<String>> {
    let tree = Language::from_path(file)
        .and_then(|language| parse_with_grammar(&mut Parser::new(), language, source.as_bytes()));
    findings
        .iter()
        .map(|finding| element_at(tree.as_ref()?, source, finding.span?.0))
        .collect()
}

/// The named elements around byte `offset`, outermost first, as `outer::inner`.
fn element_at(tree: &tree_sitter::Tree, source: &str, offset: usize) -> Option<String> {
    let mut names = Vec::new();
    let mut node = tree.root_node().descendant_for_byte_range(offset, offset);
    while let Some(at) = node {
        let field = NAMED_ELEMENTS
            .iter()
            .find(|(kind, _)| *kind == at.kind())
            .and_then(|(_, field)| at.child_by_field_name(field));
        if let Some(name) = field.and_then(|name| source.get(name.byte_range())) {
            names.push(name);
        }
        node = at.parent();
    }
    names.reverse();
    (!names.is_empty()).then(|| names.join("::"))
}

/// The findings of `rule` in `element` of `file`.
fn in_element<'d>(
    findings: &'d [Diagnostic],
    (file, source): (&Path, &str),
    (rule, element): (&str, &str),
) -> Vec<&'d Diagnostic> {
    let of_rule: Vec<&Diagnostic> = findings
        .iter()
        .filter(|finding| finding.rule_id.as_ref() == rule)
        .collect();
    let names = elements_of(file, source, &of_rule);
    of_rule
        .into_iter()
        .zip(names)
        .filter(|(_, name)| name.as_deref() == Some(element))
        .map(|(finding, _)| finding)
        .collect()
}

/// False when alone on both sides and not grown.
fn grew_in(cand: &Diagnostic, head: &[&Diagnostic], base: &[&Diagnostic]) -> bool {
    match (head, base) {
        ([_], [old]) => grew(cand, old),
        _ => true,
    }
}

/// How many lines of `copy` the tokens `other` repeat.
/// The repeat starts at one of their first `starts` tokens.
fn shared_lines(copy: &[(u64, usize)], other: &[(u64, usize)], starts: usize) -> usize {
    let top = copy.first().map_or(0, |&(_, at)| at);
    (0..starts)
        .filter_map(|start| {
            let pairs = copy.iter().zip(other.get(start..)?);
            let run = pairs
                .take_while(|&(&(mine, _), &(theirs, _))| mine == theirs)
                .count();
            let &(_, last) = copy.get(run.checked_sub(1)?)?;
            Some(last.saturating_sub(top).saturating_add(1))
        })
        .max()
        .unwrap_or(0)
}

/// The lowercase alphanumeric words of `text`.
fn words_of(text: &str) -> Vec<String> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_lowercase)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diagnostic::Severity;

    fn finding(rule_id: &'static str, line: usize, message: &str) -> Diagnostic {
        Diagnostic {
            path: Arc::from(Path::new("a.ts")),
            line,
            column: 1,
            rule_id: rule_id.into(),
            message: message.to_owned(),
            severity: Severity::Error,
            span: None,
        }
    }

    #[test]
    fn the_measure_is_the_first_number_outside_code() {
        assert_eq!(
            measure("Comment block spans 45 words (max 40)."),
            Some(45.0)
        );
        assert_eq!(measure("`f2` has volume 1234.8 (max 1000)."), Some(1234.8));
        assert_eq!(measure("Function f2 scores 7."), Some(7.0));
        assert_eq!(measure("Nothing measured here."), None);
    }

    #[test]
    fn a_measure_grows_only_when_strictly_higher() {
        let before = finding("comment-max-block-words", 2, "spans 1234.2 words");
        let same = finding("comment-max-block-words", 2, "spans 1234.2 words");
        let more = finding("comment-max-block-words", 2, "spans 1234.8 words");
        assert!(!grew(&same, &before));
        assert!(grew(&more, &before));
        assert!(!grew(&before, &more));
    }

    #[test]
    fn a_pair_with_another_key_is_a_new_finding() {
        let head = "\n  // Retry   budget.\n// More.\n";
        let base = "// Retry budget.\n// More.\n";
        let other = "// Another block.\n// More.\n";
        let mut cand = finding("comment-max-block-words", 2, "spans 50 words");
        cand.span = Some((0, head.len()));
        let mut old = finding("comment-max-block-words", 1, "spans 50 words");
        old.span = Some((0, base.len()));
        let measure = Family::Measure;
        assert_eq!(key(&cand, head), Some(vec!["//", "Retry", "budget."]));
        assert!(!new_or_grew(measure, &cand, head, Some(&old), base));
        assert!(new_or_grew(measure, &cand, head, Some(&old), other));
        assert!(new_or_grew(measure, &cand, head, None, base));
        let grown = finding("comment-max-block-words", 2, "spans 51 words");
        let grown = Diagnostic {
            span: cand.span,
            ..grown
        };
        assert!(new_or_grew(measure, &grown, head, Some(&old), base));
        let presence = Family::Presence;
        assert!(!new_or_grew(presence, &grown, head, Some(&old), base));
        assert!(new_or_grew(presence, &grown, head, Some(&old), other));
    }

    #[test]
    fn a_file_finding_matches_its_rule_at_any_line() {
        let mut old = finding("file-size-limit", 1, "File has 3001 lines");
        old.span = Some((0, 5));
        let mut longer = finding("file-size-limit", 1, "File has 3002 lines");
        longer.span = old.span;
        // Two lines deleted above head line 1: its base line is 3.
        assert!(is_base_of(Family::FileMeasure, &old, &old, 3));
        assert!(!is_base_of(Family::Measure, &old, &old, 3));
        // The first line changed, yet the file is the same.
        let file = Family::FileMeasure;
        assert!(!new_or_grew(file, &old, "a();\n", Some(&old), "b();\n"));
        assert!(new_or_grew(
            Family::Measure,
            &old,
            "a();\n",
            Some(&old),
            "b();\n"
        ));
        assert!(new_or_grew(file, &longer, "a();\n", Some(&old), "a();\n"));
    }

    #[test]
    fn the_partner_is_the_path_quoted_before_its_line() {
        let function = "Function `b` is a renamed copy of `a` in `src/x.ts` at line 3. Extract it.";
        let comment =
            "Near-duplicate comment: its 9-word opening also appears in `y.rs` at line 4.";
        assert_eq!(partner(function), Some(("src/x.ts", 3)));
        assert_eq!(partner(comment), Some(("y.rs", 4)));
        assert_eq!(partner("no partner"), None);
    }

    #[test]
    fn a_renamed_copy_is_read_at_its_line() {
        let mut cand = finding(crate::function_duplicate_detection::RULE_ID, 1, "");
        let head = "function f(a) {\n  return a + 1;\n}\n";
        cand.span = Some((0, head.len()));
        let theirs = "const z = 1;\nfunction g(a) {\n  return a + 1;\n}\n";
        let other = copied_text(&cand, head).at_line(theirs, 2);
        assert_eq!(other.count_in(theirs), 1);
        assert_eq!(copied_text(&cand, head).count_in(theirs), 0);
    }

    #[test]
    fn a_comment_copy_matches_its_opening_words() {
        let mut cand = finding(
            crate::comment_duplicate_detection::RULE_ID,
            1,
            "its 3-word opening also appears in `b.ts` at line 1.",
        );
        let head = "// One two three\n// four changed\n";
        cand.span = Some((0, head.len()));
        let needle = copied_text(&cand, head);
        assert_eq!(needle.count_in("/* one,  TWO three */ five"), 1);
        assert_eq!(needle.count_in("// one two\n// three"), 1);
        assert_eq!(needle.count_in("// one three two"), 0);
    }

    #[test]
    fn a_code_copy_matches_its_text_with_spaces_collapsed() {
        let mut cand = finding(crate::function_duplicate_detection::RULE_ID, 1, "");
        let head = "function f(a) {\n  return a + 1;\n}\n";
        cand.span = Some((0, head.len()));
        let needle = copied_text(&cand, head);
        assert_eq!(needle.count_in("function f(a) {\n\treturn a + 1;\n}"), 1);
        assert_eq!(needle.count_in("function f(a) { return a - 1; }"), 0);
    }

    /// The copy starts mid-line, on other lines, laid out otherwise.
    /// Only mine has a comment. Shape of no-clones at comply 254d80469.
    #[test]
    fn a_base_copy_is_read_as_the_detector_reads_it() {
        let copy = |source, line| BaseCopy {
            file: Path::new("a.ts"),
            source,
            line,
        };
        let mine = "const m = \"one\"\n  .trim();\nswitch (c) {\n  // mine\n  case 1: {\n    d += 1;\n  }\n}\n";
        let theirs = "x;\nconst m = \"two\".trim();\nswitch (c) {\n  case 1: { d += 1; }\n}\n";
        let grown = theirs.replace("d += 1;", "d += 2;");
        let column = "const m = \"one".len();
        let (mine, wrong) = (copy(mine, 1), copy(theirs, 1));
        let (theirs, grown) = (copy(theirs, 2), copy(grown.as_str(), 2));
        assert!(clone_as_long(8, column, &mine, &theirs));
        assert!(clone_as_long(6, column, &mine, &grown));
        assert!(!clone_as_long(7, column, &mine, &grown));
        assert!(!clone_as_long(1, column, &mine, &wrong));
    }

    #[test]
    fn an_element_pairs_only_its_one_finding_on_each_side() {
        let rule = "too-many-break-or-continue";
        let old = finding(rule, 4, "Loop has 2 exits");
        let same = finding(rule, 3, "Loop has 2 exits");
        let more = finding(rule, 3, "Loop has 3 exits");
        assert!(!grew_in(&same, &[&same], &[&old]));
        assert!(grew_in(&more, &[&more], &[&old]));
        assert!(grew_in(&same, &[&same, &old], &[&old]));
        assert!(grew_in(&same, &[&same], &[&old, &old]));
        assert!(grew_in(&same, &[&same], &[]));
    }

    #[test]
    fn a_finding_is_named_by_its_elements_outermost_first() {
        let rust = "impl Ledger {\n    fn post(&self) {\n        for x in 0..2 {}\n    }\n}\nconst TOP: u8 = 1;\n";
        let ts = "class Shop {\n  pay() {\n    while (a) {}\n  }\n}\nconst run = () => 1;\n";
        let at = |file: &str, source: &str, text: &str| {
            let mut cand = finding("cognitive-complexity", 1, "");
            cand.span = source.find(text).map(|offset| (offset, text.len()));
            elements_of(Path::new(file), source, &[&cand])
                .pop()
                .flatten()
        };
        assert_eq!(at("a.rs", rust, "for x").as_deref(), Some("Ledger::post"));
        assert_eq!(at("a.rs", rust, "fn post").as_deref(), Some("Ledger::post"));
        assert_eq!(at("a.rs", rust, "const TOP"), None);
        assert_eq!(at("a.ts", ts, "while").as_deref(), Some("Shop::pay"));
        assert_eq!(at("a.ts", ts, "() =>").as_deref(), Some("run"));
        assert_eq!(at("a.ts", ts, "nowhere"), None);
    }

    #[test]
    fn a_span_column_counts_from_its_line_start() {
        let mut cand = finding(crate::clone_detection::RULE_ID, 2, "");
        cand.span = Some(("ab\ncd".len(), 1));
        assert_eq!(span_column(&cand, "ab\ncdef\n"), 2);
        cand.span = None;
        assert_eq!(span_column(&cand, "ab\ncdef\n"), 0);
    }

    #[test]
    fn renames_map_each_new_path_to_its_old_one() {
        let renames = parse_renames(b"A\0new.ts\0M\0y.ts\0R083\0x.ts\0z.ts\0");
        assert_eq!(renames.get(Path::new("new.ts")), Some(&None));
        assert_eq!(
            renames.get(Path::new("y.ts")),
            Some(&Some(PathBuf::from("y.ts")))
        );
        assert_eq!(
            renames.get(Path::new("z.ts")),
            Some(&Some(PathBuf::from("x.ts")))
        );
    }

    #[test]
    fn each_mode_reads_its_own_base() {
        assert_eq!(base_rev(&ScanMode::WorkingTree), "");
        assert_eq!(base_rev(&ScanMode::Staged), "HEAD");
        assert_eq!(base_rev(&ScanMode::LastCommit), "HEAD~1");
        assert_eq!(base_rev(&ScanMode::Commit("abc".into())), "abc^");
        let range = ScanMode::Range("a".into(), "b".into());
        assert_eq!(base_rev(&range), "a");
        let listing = diff_args(&range, &["--name-status", "-z"]);
        assert_eq!(listing, ["diff", "-M", "--name-status", "-z", "a", "b"]);
        let commit = diff_args(&ScanMode::Commit("abc".into()), &["-z"]);
        assert_eq!(commit, ["show", "-M", "-z", "--pretty=format:", "abc"]);
    }

    #[test]
    fn hunk_headers_give_both_sides() {
        let diff = b"+++ b/a.ts\n@@ -3 +3,2 @@ fn\n-x\n+y\n+z\n@@ -9,2 +10,0 @@\n-p\n-q\n";
        let hunks = parse_hunks(diff);
        assert_eq!(
            hunks,
            [
                Hunk {
                    old: (3, 1),
                    new: (3, 2)
                },
                Hunk {
                    old: (9, 2),
                    new: (10, 0)
                }
            ]
        );
    }

    #[test]
    fn a_line_outside_the_hunks_keeps_its_base_line() {
        // Two lines inserted after line 1, then line 6 deleted.
        let hunks = [
            Hunk {
                old: (1, 0),
                new: (2, 2),
            },
            Hunk {
                old: (6, 1),
                new: (7, 0),
            },
        ];
        assert_eq!(base_line(&hunks, 1), 1);
        assert_eq!(base_line(&hunks, 4), 2);
        assert_eq!(base_line(&hunks, 7), 5);
        assert_eq!(base_line(&hunks, 8), 7);
    }

    #[test]
    fn a_slow_command_is_cut_at_the_timeout() {
        let mut sleep = Command::new("sh");
        sleep.args(["-c", "sleep 5"]);
        let out = run_bounded(&mut sleep, Duration::from_millis(100), 16);
        assert!(matches!(out, Err(CallFailure::Timeout(0))));
    }

    #[test]
    fn an_output_past_the_cap_is_refused() {
        let mut big = Command::new("sh");
        big.args(["-c", "head -c 5000 /dev/zero"]);
        let out = run_bounded(&mut big, Duration::from_secs(5), 1000);
        assert!(matches!(out, Err(CallFailure::TooLarge(1000))));
    }

    #[test]
    fn a_small_output_comes_back_whole() {
        let mut small = Command::new("sh");
        small.args(["-c", "printf abc"]);
        let out = run_bounded(&mut small, Duration::from_secs(5), 1000);
        assert!(out.is_ok_and(|done| done.stdout == b"abc"));
    }

    #[test]
    fn no_candidate_means_no_git_call() {
        let anchored = finding("comment-max-block-words", 2, "spans 50 words");
        let unlisted = finding("no-console", 9, "console");
        let mut changed = ChangedLines::default();
        changed.insert(PathBuf::from("a.ts"), [2].into());
        let (config, project) = (Config::default(), ProjectCtx::empty());
        let scope = Scope {
            mode: &ScanMode::Staged,
            changed: &changed,
            root: Path::new("/nonexistent"),
            config: &config,
            project: &project,
        };
        let mut kept = vec![anchored, unlisted];
        assert_eq!(drop_old_debt(&mut kept, &scope).ok(), Some(0));
        assert_eq!(kept.len(), 2);
    }
}
