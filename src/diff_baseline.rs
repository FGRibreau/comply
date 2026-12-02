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
use wait_timeout::ChildExt;

use crate::changed_lines::{ChangedLines, diag_in_diff, normalise_path};
use crate::cli::ScanMode;
use crate::config::Config;
use crate::diagnostic::Diagnostic;
use crate::files::Language;
use crate::project::ProjectCtx;

/// Longest wait for one `git` call.
const GIT_TIMEOUT: Duration = Duration::from_secs(10);
/// Largest base file read, in bytes.
const MAX_BASE_BYTES: usize = 8 * 1024 * 1024;
/// Largest `git` error text kept, in bytes.
const MAX_ERROR_BYTES: usize = 4096;

/// How a finding is compared with the base.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Family {
    /// The message's first number measures the block.
    Measure,
    /// The block copies another one, named in the message.
    Copy,
}

/// Families of the rules compared with the base.
/// A rule absent here keeps its findings unchanged.
fn family(rule_id: &str) -> Option<Family> {
    match rule_id {
        "comment-max-block-words" => Some(Family::Measure),
        crate::comment_duplicate_detection::RULE_ID
        | crate::function_duplicate_detection::RULE_ID => Some(Family::Copy),
        _ => None,
    }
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
    findings: FxHashMap<PathBuf, Arc<Vec<Diagnostic>>>,
    git_calls: usize,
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
            Some(Family::Copy) => self.copy_is_new(cand),
            Some(Family::Measure) => self.measure_is_new_or_grew(cand),
            None => Ok(true),
        }
    }

    /// True unless the base holds the same finding, as large.
    /// Hunks give the base line of the anchor.
    fn measure_is_new_or_grew(&mut self, cand: &Diagnostic) -> Result<bool> {
        let path: &Path = cand.path.as_ref();
        let Some(head_source) = read_head(&self.scope.root.join(path)) else {
            return Ok(true);
        };
        let Some(base_source) = self.source(path)? else {
            return Ok(true);
        };
        let line = base_line(&self.hunks(path)?, cand.line);
        let base = self.findings_of(path, &base_source);
        let old = base.iter().find(|old| {
            old.rule_id == cand.rule_id && old.line == line && old.column == cand.column
        });
        Ok(new_or_grew(cand, &head_source, old, &base_source))
    }

    /// True unless the base held both copies of the block.
    fn copy_is_new(&mut self, cand: &Diagnostic) -> Result<bool> {
        let Some(head_source) = read_head(&self.scope.root.join(&cand.path)) else {
            return Ok(true);
        };
        let Some(partner) = partner_path(&cand.message) else {
            return Ok(true);
        };
        let partner = normalise_path(Path::new(partner), self.scope.root);
        let path: &Path = cand.path.as_ref();
        let Some(mine) = self.source(path)? else {
            return Ok(true);
        };
        let needle = copied_text(cand, &head_source);
        if partner == path {
            return Ok(needle.count_in(&mine) < 2);
        }
        let Some(theirs) = self.source(&partner)? else {
            return Ok(true);
        };
        Ok(needle.count_in(&mine) == 0 || needle.count_in(&theirs) == 0)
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
        if self.renames.is_none() {
            let listing = self.git(&diff_args(self.scope.mode, &["--name-status", "-z"]))?;
            self.renames = Some(parse_renames(&listing));
        }
        let renames = self.renames.as_ref();
        Ok(match renames.and_then(|map| map.get(path)) {
            Some(old) => old.clone(),
            None => Some(path.to_path_buf()),
        })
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

    /// The base findings in the file at `path`.
    fn findings_of(&mut self, path: &Path, source: &str) -> Arc<Vec<Diagnostic>> {
        let scope = self.scope;
        let all = self
            .findings
            .entry(path.to_path_buf())
            .or_insert_with(|| Arc::new(lint_base(&scope.root.join(path), source, scope)));
        Arc::clone(all)
    }
}

/// Lints a base source with the head's config and project.
/// Only rules of the measure family run.
fn lint_base(file: &Path, source: &str, scope: &Scope<'_>) -> Vec<Diagnostic> {
    let Some(language) = Language::from_path(file) else {
        return Vec::new();
    };
    let mut defs = crate::rules::all_rule_defs();
    defs.retain(|def| family(def.meta.id) == Some(Family::Measure));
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

/// True when `cand` is new, or outgrew `old`.
/// Another key means another block: the finding is new.
fn new_or_grew(cand: &Diagnostic, head: &str, old: Option<&Diagnostic>, base: &str) -> bool {
    old.is_none_or(|old| key(cand, head) != key(old, base) || grew(cand, old))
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
fn measure(message: &str) -> Option<f64> {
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

/// The other copy's path, from "in `PATH` at line N".
fn partner_path(message: &str) -> Option<&str> {
    let end = message.rfind("` at line ")?;
    let start = message
        .get(..end)?
        .rfind("in `")?
        .saturating_add("in `".len());
    message.get(start..end)
}

/// The copied part of a block.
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
        assert_eq!(key(&cand, head), Some(vec!["//", "Retry", "budget."]));
        assert!(!new_or_grew(&cand, head, Some(&old), base));
        assert!(new_or_grew(&cand, head, Some(&old), other));
        assert!(new_or_grew(&cand, head, None, base));
        let grown = finding("comment-max-block-words", 2, "spans 51 words");
        let grown = Diagnostic {
            span: cand.span,
            ..grown
        };
        assert!(new_or_grew(&grown, head, Some(&old), base));
    }

    #[test]
    fn the_partner_is_the_path_quoted_before_its_line() {
        let function = "Function `b` is a renamed copy of `a` in `src/x.ts` at line 3. Extract it.";
        let comment =
            "Near-duplicate comment: its 9-word opening also appears in `y.rs` at line 4.";
        assert_eq!(partner_path(function), Some("src/x.ts"));
        assert_eq!(partner_path(comment), Some("y.rs"));
        assert_eq!(partner_path("no partner"), None);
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
