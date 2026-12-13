//! Diff-scoped diagnostic filtering.
//!
//! Parses `git diff --unified=0` (or `git show -U0`) for the selected
//! scan mode and returns, for each file, the set of line numbers that
//! were added or modified on the `+` side. Used by `--diff-only` to
//! drop diagnostics on pre-existing lines so CI only complains about
//! what the current change introduced.
//!
//! Rules still run on the full file so context-dependent checks work;
//! only the reporting step is filtered.

use anyhow::{Context, Result, bail};
use rustc_hash::FxHashMap;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use crate::cli::ScanMode;
use crate::diagnostic::Diagnostic;

/// Map from repo-relative file path to the 1-based line numbers that
/// the selected scan mode introduced. `BTreeSet` keeps lookups O(log n)
/// and the structure small for large diffs.
pub type ChangedLines = FxHashMap<PathBuf, BTreeSet<usize>>;

/// Compute the set of changed lines per file for the given scan mode.
/// `ScanMode::All` has no associated diff — returns an empty map and
/// the caller should have already rejected `--diff-only` at the CLI
/// layer. Kept infallible here so callers don't need a separate branch.
pub fn changed_lines(mode: &ScanMode) -> Result<ChangedLines> {
    let output = match mode {
        ScanMode::All(_) => return Ok(FxHashMap::default()),
        ScanMode::WorkingTree => run_git_diff(&["diff", "--unified=0", "--no-color"]),
        ScanMode::Staged => run_git_diff(&["diff", "--cached", "--unified=0", "--no-color"]),
        ScanMode::LastCommit => {
            run_git_diff(&["diff", "--unified=0", "--no-color", "HEAD~1", "HEAD"])
        }
        ScanMode::Commit(sha) => {
            run_git_diff(&["show", "--unified=0", "--no-color", "--pretty=format:", sha])
        }
        ScanMode::Range(from, to) => run_git_diff(&[
            "diff",
            "--unified=0",
            "--no-color",
            from.as_str(),
            to.as_str(),
        ]),
    }?;
    Ok(parse_unified_diff(&output))
}

/// True if `diag` falls on a line that appears in the changed-lines set
/// for its file. Missing file entry → dropped (the file didn't change).
#[must_use]
pub fn diag_in_diff(diag: &Diagnostic, changed: &ChangedLines) -> bool {
    changed
        .get(diag.path.as_ref() as &Path)
        .is_some_and(|lines| lines.contains(&diag.line))
}

/// Return the absolute path to the git repository root (`git rev-parse
/// --show-toplevel`). `None` if we're not in a git repo or git isn't
/// available — callers treat that as "no prefix stripping needed".
#[must_use]
pub fn git_repo_root() -> Option<PathBuf> {
    let out = Command::new("git")
        .args(["rev-parse", "--show-toplevel"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let path = String::from_utf8(out.stdout).ok()?;
    Some(PathBuf::from(path.trim()))
}

/// Run git and hand back its stdout as raw bytes.
///
/// A diff embeds the content of every changed file, so its bytes are only
/// as decodable as the files themselves — a latin-1 CSV fixture in the
/// range puts non-UTF-8 bytes in the output. Decoding happens later, per
/// header line, so a file comply does not even lint cannot fail the run.
fn run_git_diff(args: &[&str]) -> Result<Vec<u8>> {
    let mut cmd = Command::new("git");
    cmd.args(args);
    let out = cmd
        .output()
        .context("failed to invoke git for --diff-only — is git on PATH?")?;
    if !out.status.success() {
        bail!(
            "git {args:?} failed (exit {}): {}",
            out.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(out.stdout)
}

/// Parse unified-diff output into `(path → changed line numbers)`.
/// Recognises the two file-delimiter forms git emits:
///   `diff --git a/FOO b/FOO`  → used for in-place edits
///   `+++ b/FOO`               → the canonical "destination" path line
/// We key off `+++` because `diff --git` headers can lie for renames
/// (they show the OLD path). The destination path is always accurate.
///
/// A `+++ /dev/null` line means the file was deleted — we drop it.
///
/// Hunk headers are `@@ -X,Y +A,B @@` where `A` is the 1-based start
/// line on the new side and `B` is the count (default 1 when omitted,
/// 0 for pure-deletion hunks which we skip).
///
/// Works on bytes: everything between the header lines is file content
/// git copied verbatim, and a file whose language comply does not lint
/// (a latin-1 CSV fixture, say) must not be able to break the scan.
/// Only the two header forms above are decoded as text.
fn parse_unified_diff(diff: &[u8]) -> ChangedLines {
    let mut out: ChangedLines = FxHashMap::default();
    let mut current: Option<PathBuf> = None;

    for line in diff.split(|&byte| byte == b'\n') {
        if let Some(rest) = line.strip_prefix(b"+++ ") {
            current = parse_destination_path(rest);
            continue;
        }
        let Some(hunk) = line.strip_prefix(b"@@ ") else {
            continue;
        };
        let Some(path) = current.as_ref() else {
            continue;
        };
        let Some((start, count)) = parse_hunk_header(hunk) else {
            continue;
        };
        if count == 0 {
            continue;
        }
        let entry = out.entry(path.clone()).or_default();
        for n in start..start + count {
            entry.insert(n);
        }
    }
    out
}

/// Decode the destination path from a `+++ ` line — the bytes after the
/// prefix, e.g. `b/src/app.ts\t2024-01-01`.
///
/// The path is the one part of a diff comply needs as text. A path git
/// could not encode as UTF-8 names a file our own discovery pass already
/// refuses (`files::parse_git_output`), so skipping its hunks costs no
/// coverage — and skipping beats aborting the run that gates the commit.
fn parse_destination_path(rest: &[u8]) -> Option<PathBuf> {
    let Ok(text) = std::str::from_utf8(rest) else {
        eprintln!(
            "comply: --diff-only skipped a file whose diff path is not valid UTF-8: {}",
            String::from_utf8_lossy(rest).trim()
        );
        return None;
    };
    let raw = text.split('\t').next()?.trim();
    if raw == "/dev/null" {
        return None;
    }
    Some(PathBuf::from(
        raw.strip_prefix("b/").unwrap_or(raw).to_string(),
    ))
}

/// Extract `(start, count)` from a unified-diff hunk header body.
/// Input is the bytes after `@@ `, e.g. `-12,3 +14,2 @@ fn foo`.
///
/// Only the range text ahead of the closing ` @@` is decoded. What
/// follows is the context snippet git lifts straight out of the file,
/// which carries the file's own encoding — reading it as UTF-8 would
/// make an unlintable neighbour's bytes decide whether this hunk parses.
fn parse_hunk_header(body: &[u8]) -> Option<(usize, usize)> {
    let close = body.windows(3).position(|window| window == b" @@")?;
    let ranges = std::str::from_utf8(&body[..close]).ok()?;
    let plus = ranges.split_whitespace().find(|t| t.starts_with('+'))?;
    let numbers = plus.strip_prefix('+')?;
    let mut it = numbers.split(',');
    let start = it.next()?.parse().ok()?;
    let count = it.next().map_or(Some(1), |c| c.parse().ok())?;
    Some((start, count))
}

/// Keeps findings that touch a changed line.
/// With a family, a finding touches its whole span.
/// `root` resolves each path, to read spans.
/// An empty `changed` clears the input.
pub fn retain_in_diff(diagnostics: &mut Vec<Diagnostic>, changed: &ChangedLines, root: &Path) {
    let mut line_starts: FxHashMap<Arc<Path>, Option<LineStarts>> = FxHashMap::default();
    // The base judges span-kept findings by their family.
    // Without one, a touched block would bring old debt back.
    let has_family = |d: &Diagnostic| crate::diff_baseline::family(d.rule_id.as_ref()).is_some();
    diagnostics.retain(|d| {
        diag_in_diff(d, changed)
            || (has_family(d) && span_in_diff(d, changed, root, &mut line_starts))
    });
}

/// A file's byte length, then each line's start offset.
type LineStarts = (usize, Vec<usize>);

/// True if a changed line falls inside `diag`'s span.
/// `line_starts` caches each file read, `None` for an unreadable one.
fn span_in_diff(
    diag: &Diagnostic,
    changed: &ChangedLines,
    root: &Path,
    line_starts: &mut FxHashMap<Arc<Path>, Option<LineStarts>>,
) -> bool {
    let (Some((offset, len)), Some(lines)) = (diag.span, changed.get(diag.path.as_ref() as &Path))
    else {
        return false;
    };
    let file = line_starts
        .entry(Arc::clone(&diag.path))
        .or_insert_with(|| read_line_starts(&root.join(&diag.path)));
    let Some((file_len, starts)) = file.as_ref() else {
        return false;
    };
    if offset >= *file_len {
        return false;
    }
    let line_of = |byte: usize| starts.partition_point(|&start| start <= byte);
    let last_byte = offset.saturating_add(len.saturating_sub(1));
    lines
        .range(line_of(offset)..=line_of(last_byte))
        .next()
        .is_some()
}

/// Read `path` into its [`LineStarts`].
/// `None` if the file cannot be read.
/// A failed read falls back to the anchor line.
fn read_line_starts(path: &Path) -> Option<LineStarts> {
    let bytes = std::fs::read(path).ok()?;
    let newlines = memchr::memchr_iter(b'\n', &bytes).map(|newline| newline.saturating_add(1));
    Some((bytes.len(), std::iter::once(0).chain(newlines).collect()))
}

/// Normalise a diagnostic's path to repo-relative form for lookup in
/// the `ChangedLines` map. Git emits repo-relative paths; diagnostics
/// may carry absolute paths (rules get a `&Path` that can be either).
/// Strips the `repo_root` prefix when present; otherwise returns the
/// path unchanged.
#[must_use]
pub fn normalise_path(path: &Path, repo_root: &Path) -> PathBuf {
    path.strip_prefix(repo_root)
        .map_or_else(|_| path.to_path_buf(), Path::to_path_buf)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_single_hunk() {
        let diff = "\
diff --git a/foo.rs b/foo.rs
--- a/foo.rs
+++ b/foo.rs
@@ -1,0 +2,3 @@
+added line 2
+added line 3
+added line 4
";
        let got = parse_unified_diff(diff.as_bytes());
        let lines = got.get(&PathBuf::from("foo.rs")).expect("file present");
        assert_eq!(lines.iter().copied().collect::<Vec<_>>(), vec![2, 3, 4]);
    }

    #[test]
    fn parses_multiple_hunks_same_file() {
        let diff = "\
+++ b/bar.rs
@@ -1,0 +1,1 @@
+added top
@@ -10,0 +20,2 @@
+added 20
+added 21
";
        let got = parse_unified_diff(diff.as_bytes());
        let lines = got.get(&PathBuf::from("bar.rs")).expect("file present");
        assert_eq!(lines.iter().copied().collect::<Vec<_>>(), vec![1, 20, 21]);
    }

    #[test]
    fn single_line_hunk_without_count_defaults_to_one() {
        // Unified diff omits the count when it equals 1 — `+42 @@` means
        // one line added starting at line 42. The parser must treat the
        // missing count as 1, not 0, or we'd silently drop single-line
        // additions.
        let diff = "\
+++ b/baz.rs
@@ -1,0 +42 @@
+single
";
        let got = parse_unified_diff(diff.as_bytes());
        let lines = got.get(&PathBuf::from("baz.rs")).expect("file present");
        assert_eq!(lines.iter().copied().collect::<Vec<_>>(), vec![42]);
    }

    #[test]
    fn pure_deletion_hunk_emits_no_lines() {
        let diff = "\
+++ b/del.rs
@@ -5,3 +4,0 @@
-removed
-removed
-removed
";
        let got = parse_unified_diff(diff.as_bytes());
        assert!(!got.contains_key(&PathBuf::from("del.rs")));
    }

    #[test]
    fn skips_dev_null_destination() {
        let diff = "\
+++ /dev/null
@@ -1,5 +0,0 @@
-whole
-file
-deleted
";
        let got = parse_unified_diff(diff.as_bytes());
        assert!(got.is_empty());
    }

    #[test]
    fn handles_multiple_files() {
        let diff = "\
+++ b/a.rs
@@ -1,0 +1,1 @@
+a
+++ b/b.rs
@@ -1,0 +5,2 @@
+b1
+b2
";
        let got = parse_unified_diff(diff.as_bytes());
        let a = got.get(&PathBuf::from("a.rs")).expect("a.rs present");
        let b = got.get(&PathBuf::from("b.rs")).expect("b.rs present");
        assert_eq!(a.iter().copied().collect::<Vec<_>>(), vec![1]);
        assert_eq!(b.iter().copied().collect::<Vec<_>>(), vec![5, 6]);
    }

    #[test]
    fn ignores_lines_outside_hunk_headers() {
        let diff = "\
diff --git a/x.rs b/x.rs
--- a/x.rs
+++ b/x.rs
@@ -1,0 +1,1 @@
+ real
 context (unified=0 should not emit this, but tolerate it)
";
        let got = parse_unified_diff(diff.as_bytes());
        let lines = got.get(&PathBuf::from("x.rs")).expect("x.rs present");
        assert_eq!(lines.iter().copied().collect::<Vec<_>>(), vec![1]);
    }

    #[test]
    fn non_utf8_diff_body_does_not_drop_the_run_issue_8490() {
        // A CP1252 CSV fixture (0xE9 = `é`) committed on purpose so a reader's
        // latin-1 fallback stays covered. Its bytes land in the diff body of
        // every `--range … --diff-only` run touching it; the sibling `.ts`
        // change must still be attributed.
        let mut diff = Vec::new();
        diff.extend_from_slice(
            b"diff --git a/a.ts b/a.ts\n\
              --- a/a.ts\n\
              +++ b/a.ts\n\
              @@ -1 +1 @@\n\
              -export const x = 1;\n\
              +export const x = 2;\n\
              diff --git a/fixture.csv b/fixture.csv\n\
              new file mode 100644\n\
              --- /dev/null\n\
              +++ b/fixture.csv\n\
              @@ -0,0 +1,2 @@\n",
        );
        diff.extend_from_slice(b"+Nom;D\xe9signation\r\n");
        diff.extend_from_slice(b"+A;B\r\n");

        let got = parse_unified_diff(&diff);
        let ts = got.get(&PathBuf::from("a.ts")).expect("a.ts present");
        assert_eq!(ts.iter().copied().collect::<Vec<_>>(), vec![1]);
        let csv = got.get(&PathBuf::from("fixture.csv")).expect("csv present");
        assert_eq!(csv.iter().copied().collect::<Vec<_>>(), vec![1, 2]);
    }

    #[test]
    fn non_utf8_diff_body_keeps_the_staged_gate_issue_8502() {
        // Byte-for-byte the `git diff --cached --unified=0` of the issue's
        // reproducer: a latin-1 CSV appended to alongside a staged `.ts` line.
        // The gate must report the `.ts` line, which is its entire job.
        //
        // The trailing hunk-header context is where git puts the line before
        // the hunk; git strips the unprintable byte out of it (`Caf`, not
        // `Caf<0xE9>`). The third file below drops that assumption: a raw
        // 0xE9 in the context tail must not cost the file its hunk either.
        let mut diff = Vec::new();
        diff.extend_from_slice(
            b"diff --git a/a.ts b/a.ts\n\
              --- a/a.ts\n\
              +++ b/a.ts\n\
              @@ -1,0 +2 @@ export const one = 1;\n\
              +export const two = a ? b ? 1 : 2 : 3;\n\
              diff --git a/sample.csv b/sample.csv\n\
              --- a/sample.csv\n\
              +++ b/sample.csv\n\
              @@ -2,0 +3 @@ Caf\n",
        );
        diff.extend_from_slice(b"+Th\xe9\n");
        diff.extend_from_slice(b"+++ b/raw.csv\n@@ -2,0 +9 @@ Caf\xe9\n+Th\xe9\n");

        let got = parse_unified_diff(&diff);
        let ts = got.get(&PathBuf::from("a.ts")).expect("a.ts present");
        assert_eq!(ts.iter().copied().collect::<Vec<_>>(), vec![2]);
        let csv = got.get(&PathBuf::from("sample.csv")).expect("csv present");
        assert_eq!(csv.iter().copied().collect::<Vec<_>>(), vec![3]);
        let raw = got.get(&PathBuf::from("raw.csv")).expect("raw.csv present");
        assert_eq!(raw.iter().copied().collect::<Vec<_>>(), vec![9]);
    }

    #[test]
    fn non_utf8_path_skips_only_that_file() {
        // Undecodable *path*: that file alone loses its hunks (comply's file
        // discovery refuses such paths anyway), while its neighbours keep theirs.
        let mut diff = Vec::new();
        diff.extend_from_slice(b"+++ b/caf\xe9.csv\n@@ -0,0 +1 @@\n+x\n");
        diff.extend_from_slice(b"+++ b/ok.ts\n@@ -0,0 +7 @@\n+y\n");

        let got = parse_unified_diff(&diff);
        assert_eq!(got.len(), 1, "only the decodable path survives: {got:?}");
        let ok = got.get(&PathBuf::from("ok.ts")).expect("ok.ts present");
        assert_eq!(ok.iter().copied().collect::<Vec<_>>(), vec![7]);
    }

    #[test]
    fn diag_in_diff_matches_changed_line() {
        use crate::diagnostic::Severity;
        let diff = "+++ b/m.rs\n@@ -0,0 +3,2 @@\n+a\n+b\n";
        let changed = parse_unified_diff(diff.as_bytes());
        let on_hit = Diagnostic {
            path: std::sync::Arc::from(std::path::Path::new("m.rs")),
            line: 4,
            column: 1,
            rule_id: "r".into(),
            message: String::new(),
            severity: Severity::Error,
            span: None,
        };
        let on_miss = Diagnostic {
            path: std::sync::Arc::from(std::path::Path::new("m.rs")),
            line: 10,
            column: 1,
            rule_id: "r".into(),
            message: String::new(),
            severity: Severity::Error,
            span: None,
        };
        assert!(diag_in_diff(&on_hit, &changed));
        assert!(!diag_in_diff(&on_miss, &changed));
    }

    #[test]
    fn diag_in_diff_drops_file_not_in_diff() {
        use crate::diagnostic::Severity;
        let changed: ChangedLines = FxHashMap::default();
        let diag = Diagnostic {
            path: std::sync::Arc::from(std::path::Path::new("nope.rs")),
            line: 1,
            column: 1,
            rule_id: "r".into(),
            message: String::new(),
            severity: Severity::Error,
            span: None,
        };
        assert!(!diag_in_diff(&diag, &changed));
    }

    #[test]
    fn retain_in_diff_drops_stale_diagnostics() {
        use crate::diagnostic::Severity;
        let diff = "+++ b/k.rs\n@@ -0,0 +5,1 @@\n+new\n";
        let changed = parse_unified_diff(diff.as_bytes());
        let mut diags = vec![
            Diagnostic {
                path: std::sync::Arc::from(std::path::Path::new("k.rs")),
                line: 5,
                column: 1,
                rule_id: "keep".into(),
                message: String::new(),
                severity: Severity::Error,
                span: None,
            },
            Diagnostic {
                path: std::sync::Arc::from(std::path::Path::new("k.rs")),
                line: 99,
                column: 1,
                rule_id: "drop".into(),
                message: String::new(),
                severity: Severity::Error,
                span: None,
            },
        ];
        retain_in_diff(&mut diags, &changed, Path::new(""));
        assert_eq!(diags.len(), 1);
        assert_eq!(diags[0].rule_id, "keep");
    }

    /// A `label` finding on `path`, anchored on line 2, spanning `span`.
    /// Its rule has a family, so its span counts.
    fn spanned(path: &str, label: &str, span: (usize, usize)) -> Diagnostic {
        Diagnostic {
            path: std::sync::Arc::from(Path::new(path)),
            line: 2,
            column: 1,
            rule_id: "cyclomatic-complexity".into(),
            message: label.to_owned(),
            severity: crate::diagnostic::Severity::Error,
            span: Some(span),
        }
    }

    #[test]
    fn retain_in_diff_keeps_a_span_that_crosses_a_changed_line() {
        // Lines start at bytes 0, 2, 4, 6 and 8; only line 4 changed.
        // `gone.ts` changed too, but no longer exists on disk.
        let dir = tempfile::TempDir::new().unwrap();
        std::fs::write(dir.path().join("b.ts"), "a\nb\nc\nd\ne\n").unwrap();
        let diff = b"+++ b/b.ts\n@@ -4 +4 @@\n+++ b/gone.ts\n@@ -4 +4 @@\n";
        let changed = parse_unified_diff(diff);
        let mut diags = vec![
            spanned("b.ts", "lines-2-to-4", (2, 5)),
            spanned("b.ts", "lines-2-to-3", (2, 3)),
            spanned("b.ts", "past-the-end", (10, 1)),
            spanned("gone.ts", "unreadable", (2, 5)),
        ];
        retain_in_diff(&mut diags, &changed, dir.path());
        let kept: Vec<&str> = diags.iter().map(|d| d.message.as_str()).collect();
        assert_eq!(kept, ["lines-2-to-4"]);
    }

    /// A block finding: its rule, its files, where it lands.
    struct BlockCase {
        rule: &'static str,
        files: Vec<(String, String)>,
        /// The file the finding lands in.
        target: &'static str,
        anchor: usize,
        /// The last line of the block the finding names.
        last: usize,
        /// Files that make the block worse, its anchor unmoved.
        /// Empty for a rule without a measure.
        worse: Vec<(String, String)>,
    }

    impl BlockCase {
        /// The case made worse: `from` becomes `to` in `file`.
        /// Edits pile up on the same file.
        fn worse_in(mut self, file: &str, from: &str, to: &str) -> Self {
            let current = self
                .worse
                .iter()
                .chain(&self.files)
                .find(|(name, _)| name == file)
                .map(|(_, source)| source.clone())
                .unwrap();
            let rule = self.rule;
            assert_eq!(current.matches(from).count(), 1, "{rule}: `{from}`");
            set_file(&mut self.worse, file, current.replacen(from, to, 1));
            self
        }

        /// The case made worse: `from` becomes `to` in the target.
        fn worse(self, from: &str, to: &str) -> Self {
            let target = self.target;
            self.worse_in(target, from, to)
        }
    }

    /// Puts `source` at `name` in `files`, in place or added.
    fn set_file(files: &mut Vec<(String, String)>, name: &str, source: String) {
        files.retain(|(other, _)| other != name);
        files.push((name.to_string(), source));
    }

    /// A case whose rule reads `target` alone.
    fn block(
        rule: &'static str,
        target: &'static str,
        source: String,
        anchor: usize,
        last: usize,
    ) -> BlockCase {
        let files = vec![(target.to_string(), source)];
        BlockCase {
            rule,
            files,
            target,
            anchor,
            last,
            worse: Vec::new(),
        }
    }

    /// `n` lines, the `i`-th one built by `line(i)`.
    fn lines(n: usize, line: impl Fn(usize) -> String) -> String {
        (0..n).map(line).collect()
    }

    /// Four comment lines of eight words each.
    /// That is two past the block budget.
    fn block_words(prefix: &str) -> String {
        lines(4, |i| {
            format!("{prefix} alpha{i} beta gamma delta epsilon zeta eta theta.\n")
        })
    }

    /// Cases for the TypeScript backends, one file each.
    fn ts_block_cases() -> Vec<BlockCase> {
        let nested = format!("{}a(); {}", "if (a) { ".repeat(8), "} ".repeat(8));
        let halstead = (0..200)
            .map(|i| format!("v{i}"))
            .collect::<Vec<_>>()
            .join(" + ");
        let deep = "function f(a) {\n  if (a) {\n    if (a) {\n      if (a) {\n        if (a) {\n          a();\n        }\n      }\n    }\n  }\n}\n";
        let chain = "function f(a) {\n  if (a === 1) {\n    a();\n  } else if (a === 2) {\n    a();\n  } else if (a === 3) {\n    a();\n  } else if (a === 4) {\n    a();\n  }\n}\n";
        let identical = ["f", "g"].map(|name| {
            format!("function {name}(a) {{\n  const b = a + 1;\n  const c = b * 2;\n  const d = c - 3;\n  return d / 4;\n}}\n")
        });
        let union = |name: &str| format!("function {name}(a: 'x'\n  | 'y'\n  | 'z') {{}}\n");
        // A worse edit leaves the anchor line as it is.
        // Depth rules gain an ancestor on a line above it.
        vec![
            block("cognitive-complexity", "t.ts", format!("function f(a) {{\n  {nested}\n}}\nf(1);\n"), 1, 3)
                .worse("a(); ", "a(); if (a) { a(); } "),
            block("cyclomatic-complexity", "t.ts", format!("function f(a) {{\n  {}\n}}\nf(1);\n", "if (a) a(); ".repeat(16)), 1, 3)
                .worse("f(a) {\n", "f(a) {\n  if (a) a();\n"),
            block("halstead-complexity", "t.ts", format!("function f() {{\n  return {halstead};\n}}\nf();\n"), 1, 3)
                .worse("return ", "const w = v0 + v1 * v2;\n  return "),
            block("max-params", "t.ts", "function f(a,\n  b, c, d,\n  e) {}\nf();\n".into(), 1, 3)
                .worse("e) {}", "e, g) {}"),
            block("nested-control-flow", "t.ts", deep.into(), 5, 7)
                .worse("{\n  if (a) {\n", "{\n  if (a) { if (a) {\n")
                .worse("\n  }\n}\n", "\n  } }\n}\n")
                .worse("a();\n", "a(); \n"),
            block("too-many-break-or-continue", "t.ts", "function f(xs) {\n  for (const x of xs) {\n    if (x) break;\n    if (!x) break;\n  }\n}\n".into(), 2, 5)
                .worse("(!x) break;\n", "(!x) break;\n    if (x === 2) continue;\n"),
            block("max-call-chain-depth", "t.ts", "a(\n  b(\n    c(\n      d(\n        e()))));\nf();\n".into(), 1, 5)
                .worse("e()))))", "g(e())))))"),
            block("prefer-early-return", "t.ts", "function f(a) {\n  if (a) {\n    a();\n    a();\n    a();\n  }\n}\n".into(), 2, 6),
            block("prefer-switch-over-chained-if", "t.ts", chain.into(), 2, 10),
            block("no-small-switch", "t.ts", "function f(a) {\n  switch (a) {\n    case 1:\n      a();\n      break;\n  }\n}\n".into(), 2, 6),
            block("ts-no-large-string-union", "t.ts", format!("type U = 'a0'\n{};\nconst z = 1;\n", (1..=50).map(|i| format!("  | 'a{i}'\n")).collect::<String>()), 1, 51)
                .worse("  | 'a50'\n", "  | 'a50'\n  | 'a51'\n"),
            block("prisma-no-nested-include-depth", "t.ts", "prisma.user.findMany({\n  include: { a: { include: { b: { include: { c: { include: {\n    d: true,\n  } } } } } } },\n});\n".into(), 2, 4)
                .worse("findMany({\n", "findMany({ include: { z: {\n")
                .worse("\n});\n", "\n} } });\n")
                .worse("d: true,\n", "d: true, \n"),
            block("data-clumps", "t.ts", "function createUser(name,\n  email, age) {}\nfunction updateUser(name,\n  email, age) {}\nf();\n".into(), 3, 4),
            block("intermediate-variables", "t.ts", "if (a.b()\n  && c.d()\n  && e.f()) {\n  g();\n}\n".into(), 1, 3),
            block("no-identical-functions", "t.ts", identical.concat() + "f(1);\n", 7, 12),
            block("comment-max-words", "t.ts", "// one two three four five six\n// seven eight nine ten eleven twelve.\nconst z = 1;\n".into(), 1, 2)
                .worse("twelve.", "twelve thirteen."),
            block("comment-max-block-words", "t.ts", block_words("//") + "const z = 1;\n", 1, 4)
                .worse("alpha3 ", "alpha3 iota "),
            block("file-size-limit", "t.ts", "a();\n".repeat(3000) + "b();\n", 1, 3001)
                .worse("b();\n", "b();\nb();\n"),
            block("expression-complexity", "t.ts", "function f(a, b) {\n  return a.x()\n    && b.y()\n    && a.z()\n    && b.w()\n    && a.v();\n}\n".into(), 2, 6),
            block("template-indent", "t.ts", "function f() {\n  const s = `\n      alpha\n      beta\n  `;\n  return s;\n}\n".into(), 2, 5)
                .worse("      alpha\n      beta\n", "        alpha\n        beta\n"),
            block("use-type-alias", "t.ts", ["f", "g", "h"].map(union).concat() + "f(1);\n", 1, 3)
                .worse("'z') {}\nfunction g", "'z') {} \nfunction g")
                .worse("f(1);\n", &(union("k") + "f(1);\n")),
            block("workaround-reference", "t.ts", "/* Workaround for the parser:\n   it drops the last token. */\nconst a = 1;\n".into(), 1, 2),
            block("no-one-iteration-loop", "t.ts", "function f() {\n  for (let i = 0; i < 10; i++) {\n    g(i);\n    return;\n  }\n}\n".into(), 2, 5),
            block("newline-after-import", "t.ts", "import {\n  a,\n} from './a';\na();\n".into(), 1, 3),
            block("no-duplicated-branches", "t.ts", "function f(a) {\n  if (a === 1) {\n    g();\n    h();\n  } else if (a === 2) {\n    g();\n    h();\n  }\n}\n".into(), 5, 8),
        ]
    }

    /// Cases for the test, React and non-TypeScript backends.
    fn other_block_cases() -> Vec<BlockCase> {
        let nested = format!("{}g(); {}", "if a { ".repeat(8), "} ".repeat(8));
        let deep = "fn f(a: bool) {\n    if a {\n        if a {\n            if a {\n                if a {\n                    g();\n                }\n            }\n        }\n    }\n}\n";
        let clump = |name: &str| {
            format!("struct {name} {{\n    name: String,\n    email: String,\n    age: u32,\n}}\n")
        };
        let identical = ["f", "g"].map(|name| {
            format!("fn {name}(a: i32) -> i32 {{\n    let b = a + 1;\n    let c = b * 2;\n    let d = c - 3;\n    d / 4\n}}\n")
        });
        let describes = lines(6, |i| {
            format!("{}test.describe('d{i}', () => {{\n", "  ".repeat(i))
        });
        let closes: String = (0..6)
            .rev()
            .map(|i| format!("{}}});\n", "  ".repeat(i)))
            .collect();
        let words = "one two three four five six\n{0} seven eight nine ten eleven twelve.\n";
        vec![
            block("cognitive-complexity", "t.rs", format!("fn f(a: bool) {{\n    {nested}\n}}\nfn g() {{}}\n"), 1, 3)
                .worse("g(); ", "g(); if a { g(); } "),
            block("cyclomatic-complexity", "t.rs", format!("fn f(a: bool) {{\n    {}\n}}\nfn g() {{}}\n", "if a { g(); } ".repeat(16)), 1, 3)
                .worse("bool) {\n", "bool) {\n    if a { g(); }\n"),
            block("nested-control-flow", "t.rs", deep.into(), 5, 7)
                .worse("{\n    if a {\n", "{\n    if a { if a {\n")
                .worse("\n    }\n}\n", "\n    } }\n}\n")
                .worse("g();\n", "g(); \n"),
            block("too-many-break-or-continue", "t.rs", "fn f(xs: &[bool]) {\n    for x in xs {\n        if *x { break; }\n        if !*x { break; }\n    }\n}\n".into(), 2, 5)
                .worse("{ break; }\n    }", "{ break; }\n        if *x { continue; }\n    }"),
            block("rust-no-large-tuple-return", "t.rs", "pub fn f() -> (\n    String, u32,\n    bool, Vec<u8>,\n) {\n    todo!()\n}\n".into(), 1, 4)
                .worse("Vec<u8>,", "Vec<u8>, char,"),
            block("data-clumps", "t.rs", clump("CreateUser") + &clump("UpdateUser") + "fn f() {}\n", 6, 10),
            block("intermediate-variables", "t.rs", "fn f() {\n    if a.is_open()\n        && b.len() > 0\n        && c.ready\n    {\n        x();\n    }\n}\n".into(), 2, 4),
            block("no-identical-functions", "t.rs", identical.concat() + "fn h() {}\n", 7, 12),
            block("comment-max-words", "t.rs", format!("// {}fn z() {{}}\n", words.replace("{0}", "//")), 1, 2)
                .worse("twelve.", "twelve thirteen."),
            block("comment-max-words", "t.sql", format!("-- {}SELECT 1;\n", words.replace("{0}", "--")), 1, 2)
                .worse("twelve.", "twelve thirteen."),
            block("comment-max-block-words", "t.rs", block_words("//") + "fn z() {}\n", 1, 4)
                .worse("alpha3 ", "alpha3 iota "),
            block("comment-max-block-words", "t.sql", block_words("--") + "SELECT 1;\n", 1, 4)
                .worse("alpha3 ", "alpha3 iota "),
            block("playwright-max-expects", "t.spec.ts", format!("import {{ test, expect }} from '@playwright/test';\ntest('x', async () => {{\n{}}});\ntest('y', async () => {{}});\n", "  expect(1).toBe(1);\n".repeat(6)), 2, 9)
                .worse("});\ntest('y'", "  expect(1).toBe(1);\n});\ntest('y'"),
            block("playwright-max-nested-describe", "t.spec.ts", format!("import {{ test }} from '@playwright/test';\n{describes}{}test('t', () => {{}});\n{closes}", "  ".repeat(6)), 7, 9)
                .worse("('d0', () => {\n", "('d0', () => { test.describe('dx', () => {\n")
                .worse("\n});\n", "\n}); });\n")
                .worse("{});\n", "{}); \n"),
            block("no-large-snapshots", "t.test.ts", format!("test('x', () => {{\n  expect(v).toMatchInlineSnapshot(`\n{}  `);\n}});\n", "    row\n".repeat(51)), 2, 54)
                .worse("  `);", "    row\n  `);"),
            block("react-no-giant-component", "t.tsx", format!("function Big() {{\n{}  return <div />;\n}}\nf();\n", "  a();\n".repeat(300)), 1, 303)
                .worse("  return <div />;", "  a();\n  return <div />;"),
            block("react-prefer-use-reducer", "t.tsx", format!("function C() {{\n{}  return <div />;\n}}\nf();\n", lines(5, |i| format!("  const [s{i}] = useState(0);\n"))), 1, 8)
                .worse("  return <div />;", "  const [s5] = useState(0);\n  return <div />;"),
            block("require-hook", "t.test.ts", "import { test } from 'vitest';\nsetup(\n  1,\n  2);\ntest('x', () => {});\n".into(), 2, 4),
            block("expression-complexity", "t.rs", "fn f(a: &A) -> bool {\n    a.x()\n        && a.y()\n        && a.z()\n        && a.w()\n        && a.v()\n}\n".into(), 2, 6),
            block("rust-loop-collect-into-existing-vec", "t.rs", "fn f(src: Vec<u8>) {\n    let mut dst = Vec::new();\n    for x in src {\n        dst.push(x);\n    }\n}\n".into(), 3, 5),
            block("no-abusive-eslint-disable", "t.rs", "/* eslint-disable-next-line\n */\nfn f() {}\n".into(), 1, 2),
            block("workaround-reference", "t.rs", "/* Workaround for the parser:\n   it drops the last token. */\nfn f() {}\n".into(), 1, 2),
            // comply-ignore: sql-singular-table-names — fixture of this rule.
            block("sql-singular-table-names", "t.rs", "fn f() -> &'static str {\n    \"CREATE TABLE users (\n        id INT\n    )\"\n}\n".into(), 2, 4),
            // comply-ignore: sql-constraint-naming-convention, sql-fk-naming-convention — fixture of these rules.
            block("sql-fk-naming-convention", "t.rs", "fn f() -> &'static str {\n    \"CREATE TABLE b (\n        a_id INT,\n        CONSTRAINT fk_a FOREIGN KEY (a_id) REFERENCES a(id)\n    )\"\n}\n".into(), 2, 5),
            block("god-object-field-count", "t.rs", format!("pub struct Big {{\n{}}}\nimpl Big {{\n    fn f(&self) {{}}\n}}\n", lines(16, |i| format!("    f{i}: u8,\n"))), 1, 18)
                .worse("    f15: u8,\n", "    f15: u8,\n    f16: u8,\n"),
            block("rust-string-push-str-format", "t.rs", "fn f(s: &mut String, a: u8) {\n    s.push_str(&format!(\n        \"{}\",\n        a\n    ));\n}\n".into(), 2, 5),
            block("banned-comment-phrases", "t.rs", "/* This is a temporary fix\n   for the parser. */\nfn f() {}\n".into(), 1, 2),
            // comply-ignore: sql-no-drop-column-without-expand — fixture of this rule.
            block("sql-no-drop-column-without-expand", "t.rs", "fn f() -> &'static str {\n    \"ALTER TABLE t\n        DROP COLUMN c\"\n}\n".into(), 2, 3),
            block("ui-no-display-none-exit", "t.css", ".panel {\n  transition: opacity 0.3s;\n}\n.panel--hidden {\n  display: none;\n  color: red;\n}\n".into(), 4, 7),
            block("ui-tabular-nums-on-data", "t.css", ".price {\n  color: red;\n  font-size: 2em;\n}\n".into(), 1, 4),
            block("ui-text-balance-headings", "t.css", "h1,\nh2 {\n  color: red;\n}\n".into(), 1, 4),
            block("ui-antialiased-on-root", "t.css", "html {\n  color: red;\n  margin: 0;\n}\n".into(), 1, 4),
            block("css-font-family-quotes", "t.css", "body {\n  font-family: Helvetica Neue,\n    Arial,\n    sans-serif;\n}\n".into(), 2, 4),
            block("perf-font-face-display-swap", "t.css", "@font-face {\n  font-family: \"X\";\n  src: url(x.woff2);\n}\n".into(), 1, 4),
            block("css-no-empty-block", "t.css", ".a {\n}\n.b {\n  color: red;\n}\n".into(), 1, 2),
            block("use-vue-valid-template-root", "t.vue", "<template>\n  </template>\n".into(), 1, 2),
            block("a11y-alt-text", "t.vue", "<template>\n  <img\n    :src=\"x\"\n  >\n</template>\n".into(), 2, 4),
            block("axum-cors-regex-unanchored", "t.rs", "fn app() {\n    let cors = CorsLayer::new().allow_origin(AllowOrigin::predicate(|o, _| {\n        Regex::new(r\"^https://.*\\.example\\.com\").unwrap().is_match(o.as_bytes())\n    }));\n}\n".into(), 2, 4),
            block("rust-const-for-static-no-interior-mut", "t.rs", "static TEMPLATE: &str = r\"\nresolver: lts-14.27\n\";\nfn f() {}\n".into(), 1, 3),
            block("rust-no-allow-without-reason", "t.rs", "#[allow(\n    foo,\n    bar,\n)]\nfn f() {}\n".into(), 1, 4),
            block("rust-select-in-loop-unpinned", "t.rs", "async fn run(conn: &mut Conn, rx: &mut Receiver<u32>) {\n    loop {\n        tokio::select! {\n            frame = read_frame(&mut conn) => { handle(frame); }\n            Some(msg) = rx.recv() => { send(msg); }\n        }\n    }\n}\n".into(), 3, 6),
            block("rust-unsafe-ffi-isolation", "t.rs", "#[link(name = \"foo\")]\nextern \"C\" {\n    fn foo();\n}\nfn f() {}\n".into(), 2, 4),
            // comply-ignore: sql-no-now-in-transaction — fixture of this rule.
            block("sql-no-now-in-transaction", "t.rs", "fn f() { let q = r#\"BEGIN;\nINSERT INTO log (ts) VALUES (NOW());\nCOMMIT;\"#; }\n".into(), 1, 3),
        ]
    }

    /// Cases whose rule reads several files.
    fn cross_file_block_cases() -> Vec<BlockCase> {
        let files = |pairs: &[(&str, String)]| -> Vec<(String, String)> {
            pairs
                .iter()
                .map(|(name, source)| (name.to_string(), source.clone()))
                .collect()
        };
        let clone = lines(20, |i| {
            format!("const value_{i} = computeExpensive({i}, \"param_{i}\");\n")
        });
        let tail_a = lines(8, |i| format!("  const a_{i} = buildA({i}, \"a_{i}\");\n"));
        let tail_b = lines(8, |i| format!("  b_{i} = buildB({i}, \"b_{i}\");\n"));
        let total = |name: &str| {
            format!(
                "export function {name}(items) {{\n  let sum = 0;\n  for (const item of items) {{\n    sum += item.price * item.qty;\n  }}\n  return sum;\n}}\n"
            )
        };
        let comment = "// The cache keeps one entry per tenant and evicts the oldest entry\n// once the tenant quota is reached for the current billing day.\n";
        let mut hub = vec![(
            "hub.ts".to_string(),
            "export function x() {\n  return 1;\n}\n".to_string(),
        )];
        hub.extend((0..12).map(|i| {
            (
                format!("u{i}.ts"),
                "import { x } from './hub';\nx();\n".to_string(),
            )
        }));
        // Not an importer yet: the worse case makes it one.
        hub.push(("v.ts".to_string(), "export const v = 1;\n".to_string()));
        let react = r#"{"name":"t","version":"0.0.0","dependencies":{"react":"^18.0.0"}}"#;
        let case = |rule: &'static str,
                    files: Vec<(String, String)>,
                    target: &'static str,
                    anchor: usize,
                    last: usize| {
            BlockCase {
                rule,
                files,
                target,
                anchor,
                last,
                worse: Vec::new(),
            }
        };
        vec![
            case("god-module", hub, "hub.ts", 1, 3)
                .worse_in(
                    "v.ts",
                    "export const v",
                    "import { x } from './hub';\nx();\nexport const v",
                )
                .worse("}\n", "} \n"),
            case(
                "react-no-chained-filter-map-reduce",
                files(&[
                    ("package.json", react.into()),
                    (
                        "t.tsx",
                        "xs.filter(f)\n  .map(g)\n  .reduce(h);\ny();\n".into(),
                    ),
                ]),
                "t.tsx",
                1,
                3,
            ),
            case(
                "react-refresh-only-export-components",
                files(&[
                    ("package.json", react.into()),
                    (
                        "t.tsx",
                        "import React from 'react';\nexport function App() {\n  return <div />;\n}\nexport function helper(a) {\n  return a;\n}\n".into(),
                    ),
                ]),
                "t.tsx",
                5,
                7,
            ),
            case(
                "avoid-importing-barrel-files",
                files(&[
                    ("index.ts", "export * from './x';\n".into()),
                    ("x.ts", "export const x = 1;\n".into()),
                    ("t.ts", "import {\n  x,\n} from './index';\nx();\n".into()),
                ]),
                "t.ts",
                1,
                3,
            ),
            case(
                "no-clones",
                files(&[
                    ("a.ts", format!("{clone}function tailA() {{\n{tail_a}}}\n")),
                    ("b.ts", format!("{clone}class TailB {{\n{tail_b}}}\n")),
                ]),
                "b.ts",
                1,
                20,
            ),
            case(
                "no-duplicate-function",
                files(&[
                    ("a.ts", total("total") + "export const z = 1;\n"),
                    ("b.ts", total("sumAll") + "export class Z {}\n"),
                ]),
                "b.ts",
                1,
                7,
            ),
            // The project's config turns this rule on.
            case(
                "require-readable-spacing",
                files(&[
                    (
                        "comply.toml",
                        "[rules.require-readable-spacing]\ndisabled = false\n".into(),
                    ),
                    ("t.ts", "x();\nif (a) {\n  b();\n}\n\ny();\n".into()),
                ]),
                "t.ts",
                2,
                4,
            ),
            case(
                "no-duplicate-comments",
                files(&[
                    ("a.ts", format!("{comment}export const a = 1;\n")),
                    ("b.ts", format!("{comment}export class B {{}}\n")),
                ]),
                "b.ts",
                1,
                2,
            ),
        ]
    }

    /// Cases for the Kubernetes manifests, one file each.
    /// Rules that flag the same node share a manifest.
    fn k8s_block_cases() -> Vec<BlockCase> {
        let deployment = "apiVersion: apps/v1\nkind: Deployment\nspec:\n  template:\n    spec:\n      containers:\n      - name: app\n        image: nginx:1.0\n";
        let manifest = |kind: &str, body: &str| format!("apiVersion: apps/v1\nkind: {kind}\n{body}");
        let host_path = |path: &str| {
            format!("apiVersion: v1\nkind: Pod\nspec:\n  volumes:\n  - name: host\n    hostPath:\n      path: {path}\n  containers:\n  - name: app\n    image: nginx:1.0\n")
        };
        let role = |rules: &str| {
            format!("apiVersion: rbac.authorization.k8s.io/v1\nkind: ClusterRole\nrules:\n{rules}")
        };
        let containers = [
            "k8s-disallow-privilege-escalation",
            "k8s-require-drop-all-caps",
            "k8s-require-liveness-probe",
            "k8s-require-read-only-root",
            "k8s-require-readiness-probe",
            "k8s-require-resource-limits",
            "k8s-require-resource-requests",
            "k8s-require-run-as-non-root",
        ];
        let mut cases: Vec<BlockCase> = containers
            .into_iter()
            .map(|rule| block(rule, "k.yaml", deployment.into(), 7, 8))
            .collect();
        let bare = manifest("Deployment", "spec: {}\n");
        cases.extend(
            ["k8s-require-network-policy", "k8s-require-pod-disruption-budget"]
                .map(|rule| block(rule, "k.yaml", bare.clone(), 1, 3)),
        );
        cases.extend(
            [
                ("k8s-no-docker-sock-mount", "/var/run/docker.sock"),
                ("k8s-no-sensitive-host-mounts", "/etc"),
                ("k8s-no-writable-host-mount", "/data"),
            ]
            .map(|(rule, path)| block(rule, "k.yaml", host_path(path), 5, 7)),
        );
        // A wildcard list spans its lines only in block style.
        cases.extend([
            ("k8s-rbac-no-create-pods", "- resources: [\"pods\"]\n  verbs: [\"create\"]\n", 4, 5),
            ("k8s-rbac-no-secret-access", "- resources: [\"secrets\"]\n  verbs: [\"get\"]\n", 4, 5),
            ("k8s-rbac-no-wildcard-resources", "- resources:\n  - \"*\"\n  verbs: [\"get\"]\n", 4, 5),
            ("k8s-rbac-no-wildcard-verbs", "- resources: [\"pods\"]\n  verbs:\n  - \"*\"\n", 5, 6),
        ]
        .map(|(rule, rules, anchor, last)| block(rule, "k.yaml", role(rules), anchor, last)));
        cases.extend([
            block("k8s-priority-class-name", "k.yaml", deployment.into(), 1, 8),
            block("k8s-require-standard-labels", "k.yaml", manifest("Deployment", "metadata:\n  name: app\n"), 1, 4),
            block("k8s-rolling-update-zero-unavailable", "k.yaml", manifest("Deployment", "spec:\n  replicas: 3\n"), 1, 4),
            block("k8s-dnsconfig-options", "k.yaml", "apiVersion: v1\nkind: Pod\nspec:\n  containers:\n  - name: app\n    image: nginx:1.0\n".into(), 1, 6),
            block("k8s-mismatching-selector", "k.yaml", manifest("Deployment", "spec:\n  selector:\n    matchLabels:\n      app: foo\n  template:\n    metadata:\n      labels:\n        app: bar\n    spec:\n      containers:\n      - name: app\n        image: nginx:1.0\n"), 5, 6),
            block("k8s-no-plaintext-secret-in-git", "k.yaml", "apiVersion: v1\nkind: Secret\nmetadata:\n  name: s\ndata:\n  password: aHVudGVyMg==\n".into(), 5, 6),
            block("k8s-dangling-hpa", "k.yaml", "apiVersion: autoscaling/v2\nkind: HorizontalPodAutoscaler\nmetadata:\n  name: web-hpa\nspec:\n  scaleTargetRef:\n    apiVersion: apps/v1\n    kind: Deployment\n    name: web\n  minReplicas: 2\n  maxReplicas: 5\n".into(), 7, 9),
            block("k8s-dangling-network-policy", "k.yaml", "apiVersion: networking.k8s.io/v1\nkind: NetworkPolicy\nmetadata:\n  name: deny\nspec:\n  podSelector:\n    matchLabels:\n      app: web\n".into(), 7, 8),
            block("k8s-dangling-network-policy-peer", "k.yaml", "apiVersion: networking.k8s.io/v1\nkind: NetworkPolicy\nmetadata:\n  name: allow\nspec:\n  podSelector: {}\n  ingress:\n  - from:\n    - podSelector:\n        matchLabels:\n          app: web\n".into(), 10, 11),
            block("k8s-env-value-from-resolves", "k.yaml", "apiVersion: v1\nkind: Pod\nmetadata:\n  name: web\nspec:\n  containers:\n  - name: app\n    image: nginx\n    env:\n    - name: DB_PASSWORD\n      valueFrom:\n        secretKeyRef:\n          name: db-secret\n          key: password\n".into(), 13, 14),
        ]);
        cases
    }

    /// Every case of the block inventory.
    fn all_block_cases() -> Vec<BlockCase> {
        let mut cases = ts_block_cases();
        cases.extend(other_block_cases());
        cases.extend(k8s_block_cases());
        cases.extend(cross_file_block_cases());
        cases
    }

    /// Backends of block rules whose findings carry no span.
    /// Their anchor line alone keeps them.
    fn spanless_cases() -> Vec<(&'static str, &'static str, &'static str)> {
        vec![
            (
                "ui-tabular-nums-on-data",
                "t.tsx",
                "export const P = () => <span className=\"price\">1</span>;\n",
            ),
            (
                "no-abusive-eslint-disable",
                "t.ts",
                "// eslint-disable-next-line\nexport const a = 1;\n",
            ),
            (
                "no-abusive-eslint-disable",
                "t.vue",
                "<script>\n// eslint-disable-next-line\nconst a = 1;\n</script>\n",
            ),
            (
                "sql-singular-table-names",
                "t.ts",
                // comply-ignore: sql-singular-table-names — fixture of this rule.
                "export const q = 'CREATE TABLE users (id INT)';\n",
            ),
            (
                "sql-fk-naming-convention",
                "t.ts",
                // comply-ignore: sql-constraint-naming-convention, sql-fk-naming-convention — fixture of these rules.
                "export const q = 'CREATE TABLE b (a_id INT, CONSTRAINT fk_a FOREIGN KEY (a_id) REFERENCES a(id))';\n",
            ),
            (
                "banned-comment-phrases",
                "t.ts",
                "// This is a temporary fix.\nexport const a = 1;\n",
            ),
            (
                "banned-comment-phrases",
                "t.vue",
                "<script>\n// This is a temporary fix.\nconst a = 1;\n</script>\n",
            ),
            (
                "sql-no-drop-column-without-expand",
                "t.ts",
                // comply-ignore: sql-no-drop-column-without-expand — fixture of this rule.
                "export const q = 'ALTER TABLE t DROP COLUMN c';\n",
            ),
            (
                "sql-no-drop-column-without-expand",
                "migrations/1.sql",
                // comply-ignore: sql-no-drop-column-without-expand — fixture of this rule.
                "ALTER TABLE t DROP COLUMN c;\n",
            ),
            (
                "no-duplicated-branches",
                "t.rs",
                "fn f(a: u8) {\n    if a == 1 {\n        g();\n    } else if a == 2 {\n        g();\n    }\n}\n",
            ),
            (
                "a11y-alt-text",
                "t.tsx",
                "export const A = () => <img\n  src=\"x\"\n/>;\n",
            ),
            (
                "sql-no-now-in-transaction",
                "t.ts",
                // comply-ignore: sql-no-now-in-transaction — fixture of this rule.
                "export const q = `BEGIN;\nINSERT INTO log (ts) VALUES (NOW());\nCOMMIT;`;\n",
            ),
            // Their React backends span blocks, in tests only.
            (
                "react-no-interleaved-layout-rw",
                "t.tsx",
                "function thrash() {\n  const w = el.offsetWidth;\n  el.style.width = w + \"px\";\n  const h = el.offsetHeight;\n}\n",
            ),
            (
                "react-no-reset-all-state-on-prop-change",
                "t.tsx",
                "useEffect(() => {\n  setName('');\n  setEmail('');\n  setAge(0);\n}, [userId]);\n",
            ),
            (
                "react-no-use-client-without-client-api",
                "t.tsx",
                "\"use client\";\nexport function Title() { return <h1>Hi</h1>; }\n",
            ),
        ]
    }

    /// Writes `files` in `root`, then lints them for `rule` alone.
    /// Goes through the production entry points.
    fn lint_files(
        root: &Path,
        rule: &str,
        sources: &[(String, String)],
    ) -> (Vec<Diagnostic>, Arc<crate::project::ProjectCtx>) {
        // The project root is `root`, as in a real checkout.
        std::fs::write(root.join("package.json"), "{}\n").unwrap();
        let mut files = Vec::new();
        for (name, source) in sources {
            let path = root.join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, source).unwrap();
            if let Some(language) = crate::files::Language::from_path(&path) {
                files.push(crate::files::SourceFile { path, language });
            }
        }
        let refs: Vec<&crate::files::SourceFile> = files.iter().collect();
        let config = crate::config::Config::load_from(root).unwrap();
        let project = Arc::new(crate::project::ProjectCtx::load(&refs, &config));
        let filter = [rule.to_string()];
        let mut found =
            crate::engine::lint_files_with_project(&refs, &config, &project, Some(&filter))
                .unwrap();
        found.extend(crate::run_cross_file_rules(&filter, &refs, &config));
        found.retain(|d| d.rule_id == rule);
        (found, project)
    }

    /// A diff that changes `line` of `path` and nothing else.
    fn changed_on(path: &Path, line: usize) -> ChangedLines {
        ChangedLines::from_iter([(path.to_path_buf(), BTreeSet::from([line]))])
    }

    /// Why `case` fails, or `None` when it passes.
    fn block_case_failure(case: &BlockCase) -> Option<String> {
        let dir = tempfile::TempDir::new().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let target = root.join(case.target);
        let (mut found, _) = lint_files(&root, case.rule, &case.files);
        let Some(index) = found
            .iter()
            .position(|d| &*d.path == target.as_path() && d.line == case.anchor)
        else {
            let got: Vec<_> = found.iter().map(|d| (d.path.file_name(), d.line)).collect();
            return Some(format!(
                "{} {}: no finding on line {}, got {got:?}",
                case.rule, case.target, case.anchor
            ));
        };
        let finding = found.swap_remove(index);
        let Some(span) = finding.span else {
            return Some(format!(
                "{} {}: the finding has no span",
                case.rule, case.target
            ));
        };
        let mut kept = vec![finding];
        retain_in_diff(&mut kept, &changed_on(&target, case.last), Path::new(""));
        if kept.is_empty() {
            return Some(format!(
                "{} {}: span {span:?} misses line {}",
                case.rule, case.target, case.last
            ));
        }
        let after = case.last.saturating_add(1);
        retain_in_diff(&mut kept, &changed_on(&target, after), Path::new(""));
        (!kept.is_empty()).then(|| {
            format!(
                "{} {}: span {span:?} reaches line {after}",
                case.rule, case.target
            )
        })
    }

    /// A rule without a family keeps its anchor line alone.
    /// The base could not tell its old debt.
    #[test]
    fn a_span_keeps_a_finding_only_for_a_rule_with_a_family() {
        // Lines start at bytes 0, 2, 4, 6 and 8.
        let dir = tempfile::TempDir::new().unwrap();
        std::fs::write(dir.path().join("b.ts"), "a\nb\nc\nd\ne\n").unwrap();
        let rule = "a-rule-without-a-family";
        assert!(crate::diff_baseline::family(rule).is_none());
        // Lines 2 to 4, anchored on line 2.
        let mut kept = vec![Diagnostic {
            rule_id: rule.into(),
            ..spanned("b.ts", "block", (2, 5))
        }];
        retain_in_diff(&mut kept, &changed_on(Path::new("b.ts"), 2), dir.path());
        assert_eq!(kept.len(), 1, "the anchor line keeps it");
        retain_in_diff(&mut kept, &changed_on(Path::new("b.ts"), 3), dir.path());
        assert!(kept.is_empty(), "{kept:?}");
    }

    /// A diff on any block line keeps the finding.
    /// A diff on the line after the block drops it.
    #[test]
    fn diff_only_keeps_a_block_finding_through_its_last_line() {
        let cases = all_block_cases();
        assert!(
            cases.iter().all(|case| case.anchor < case.last),
            "each block ends past its anchor"
        );
        let failures: Vec<String> = cases.iter().filter_map(block_case_failure).collect();
        assert!(failures.is_empty(), "{failures:#?}");
    }

    /// Each spanless backend reports, and without a span.
    /// One that gains a span needs a block case.
    #[test]
    fn spanless_backends_report_without_a_span() {
        let failures: Vec<String> = spanless_cases()
            .into_iter()
            .filter_map(|(rule, target, source)| {
                let dir = tempfile::TempDir::new().unwrap();
                let files = [(target.to_owned(), source.to_owned())];
                let (found, _) = lint_files(dir.path(), rule, &files);
                let is_spanless = !found.is_empty() && found.iter().all(|d| d.span.is_none());
                (!is_spanless).then(|| format!("{rule} {target}: {found:?}"))
            })
            .collect();
        assert!(failures.is_empty(), "{failures:#?}");
    }

    /// Each in-process backend of a block rule has a case.
    /// A spanless backend has its spanless case instead.
    #[test]
    fn block_cases_cover_every_backend_of_their_rule() {
        use crate::rules::backend::Backend;
        let cases = all_block_cases();
        let spanless = spanless_cases();
        let mut missing = Vec::new();
        for rule in crate::rules::all_rule_defs_static() {
            let languages: Vec<_> = cases
                .iter()
                .map(|case| (case.rule, case.target))
                .chain(spanless.iter().map(|(id, target, _)| (*id, *target)))
                .filter(|(id, _)| *id == rule.meta.id)
                .map(|(_, target)| crate::files::Language::from_path(Path::new(target)))
                .collect();
            let covered: Vec<_> = rule
                .backends
                .iter()
                .filter(|(language, _)| languages.contains(&Some(*language)))
                .map(|(_, backend)| std::mem::discriminant(backend))
                .collect();
            if languages.is_empty() {
                continue;
            }
            for (language, backend) in &rule.backends {
                let in_process = matches!(
                    backend,
                    Backend::Oxc(_) | Backend::TreeSitter(_) | Backend::Text(_)
                );
                if in_process && !covered.contains(&std::mem::discriminant(backend)) {
                    missing.push(format!("{} {language:?}", rule.meta.id));
                }
            }
        }
        assert!(
            missing.is_empty(),
            "block rules without a case: {missing:?}"
        );
    }

    /// The family table names exactly the block rules.
    /// A measured rule has a worse case, and a measure.
    #[test]
    fn every_block_rule_has_a_family() {
        use crate::diff_baseline::{FAMILIES, Family, family, measure};
        let cases = all_block_cases();
        let mut failures: Vec<String> = FAMILIES
            .iter()
            .filter(|(id, _)| !cases.iter().any(|case| case.rule == *id))
            .map(|(id, _)| format!("{id}: a family, but no case"))
            .collect();
        for case in &cases {
            let label = format!("{} {}", case.rule, case.target);
            let Some(kind) = family(case.rule) else {
                failures.push(format!("{label}: no family"));
                continue;
            };
            let measured = matches!(kind, Family::Measure | Family::FileMeasure | Family::FanIn);
            if measured && case.worse.is_empty() {
                failures.push(format!("{label}: measured, but no worse case"));
            }
            if matches!(kind, Family::Measure | Family::FileMeasure) {
                let dir = tempfile::TempDir::new().unwrap();
                let (found, _) = lint_files(dir.path(), case.rule, &case.files);
                if found.is_empty() || found.iter().any(|d| measure(&d.message).is_none()) {
                    failures.push(format!("{label}: a message without a measure"));
                }
            }
        }
        assert!(failures.is_empty(), "{failures:#?}");
    }

    /// Longest wait for the child run of the unit tests.
    const CHILD_RUN_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(900);

    /// The findings of a rerun of these tests.
    /// Each finding is one row.
    /// The rerun happens once, for every test that reads it.
    fn child_record() -> &'static str {
        static RECORD: std::sync::OnceLock<String> = std::sync::OnceLock::new();
        RECORD.get_or_init(run_child)
    }

    /// Reruns these tests, each rule harness recording its findings.
    fn run_child() -> String {
        use crate::rules::test_helpers::SPAN_RECORD_ENV;
        let dir = tempfile::TempDir::new().unwrap();
        let record = dir.path().join("spans.tsv");
        let log_path = dir.path().join("child.log");
        let log = std::fs::File::create(&log_path).unwrap();
        let mut child = Command::new(std::env::current_exe().unwrap())
            .arg("--quiet")
            .env(SPAN_RECORD_ENV, &record)
            .stdout(log.try_clone().unwrap())
            .stderr(log)
            .spawn()
            .unwrap();
        let status = wait_timeout::ChildExt::wait_timeout(&mut child, CHILD_RUN_TIMEOUT).unwrap();
        if status.is_none() {
            child.kill().unwrap();
            panic!("the child run outlasted {CHILD_RUN_TIMEOUT:?}");
        }
        // A failing fixture still records; its own test reports it.
        let output = std::fs::read_to_string(&log_path).unwrap();
        assert!(
            output.contains("test result:"),
            "the child run stopped:\n{output}"
        );
        assert!(
            !output.contains("span record"),
            "a record write failed:\n{output}"
        );
        let record_text = std::fs::read_to_string(&record).unwrap();
        assert!(!record_text.is_empty(), "no harness recorded a finding");
        record_text
    }

    /// A finding over several lines needs a family.
    /// Only a spanless case excuses its rule.
    #[test]
    fn every_block_a_rule_fixture_finds_has_a_family() {
        use std::collections::BTreeMap;
        if std::env::var_os(crate::rules::test_helpers::SPAN_RECORD_ENV).is_some() {
            return;
        }
        let record_text = child_record();
        let spanless: Vec<&str> = spanless_cases().iter().map(|(rule, ..)| *rule).collect();
        let mut silent: BTreeMap<&str, BTreeMap<&str, usize>> = BTreeMap::new();
        for row in record_text.lines() {
            let fields: Vec<&str> = row.split('\t').collect();
            let [rule, first, last, extension] = fields[..] else {
                panic!("a malformed record row: {row:?}");
            };
            let (first, last): (usize, usize) = (first.parse().unwrap(), last.parse().unwrap());
            let excused = crate::diff_baseline::family(rule).is_some() || spanless.contains(&rule);
            if last > first && !excused {
                let blocks = silent
                    .entry(rule)
                    .or_default()
                    .entry(extension)
                    .or_default();
                *blocks = blocks.saturating_add(1);
            }
        }
        let listed: Vec<String> = silent
            .iter()
            .map(|(rule, blocks)| format!("{rule}: blocks by extension {blocks:?}"))
            .collect();
        assert!(
            listed.is_empty(),
            "block rules without a family: {listed:#?}"
        );
    }

    /// In-process rules that no test finds.
    /// The list was frozen with this guard.
    const RULES_WITHOUT_A_FINDING: &str = include_str!("rules_without_a_finding.txt");

    /// Entries of that list. It only goes down.
    const RULES_WITHOUT_A_FINDING_CEILING: usize = 504;

    /// A test finds each in-process rule.
    /// The frozen list holds the exceptions.
    /// A listed rule has none, and the list never grows.
    #[test]
    fn every_rule_outside_the_frozen_list_has_a_finding() {
        use crate::rules::backend::Backend;
        use std::collections::BTreeSet;
        if std::env::var_os(crate::rules::test_helpers::SPAN_RECORD_ENV).is_some() {
            return;
        }
        let found: BTreeSet<&str> = child_record()
            .lines()
            .filter_map(|row| row.split('\t').next())
            .collect();
        let listed: BTreeSet<&str> = RULES_WITHOUT_A_FINDING
            .lines()
            .filter(|line| !line.is_empty() && !line.starts_with('#'))
            .collect();
        let defs = crate::rules::all_rule_defs_static();
        let mut failures: Vec<String> = listed
            .iter()
            .filter(|id| !defs.iter().any(|def| def.meta.id == **id))
            .map(|id| format!("{id}: listed, but no rule has this id"))
            .collect();
        for def in defs {
            let id = def.meta.id;
            let in_process = def.backends.iter().any(|(_, backend)| {
                matches!(
                    backend,
                    Backend::Oxc(_) | Backend::TreeSitter(_) | Backend::Text(_)
                )
            });
            let unseen = in_process && !found.contains(id);
            if unseen && !listed.contains(id) {
                failures.push(format!("{id}: no test finds it; write one, never list it"));
            }
            if !unseen && listed.contains(id) {
                failures.push(format!("{id}: a test finds it now; drop it from the list"));
            }
        }
        if listed.len() > RULES_WITHOUT_A_FINDING_CEILING {
            failures.push(format!(
                "the list grew to {}: write a test that finds the rule instead",
                listed.len()
            ));
        }
        if listed.len() < RULES_WITHOUT_A_FINDING_CEILING {
            failures.push(format!("the list shrank: lower the ceiling to {}", listed.len()));
        }
        assert!(failures.is_empty(), "{failures:#?}");
    }

    /// Offsets of the `.check(&` and `.run_on_semantic(&` calls in `source`.
    /// No `recorded(` of their statement wraps them.
    fn unrecorded_calls(source: &str) -> Vec<usize> {
        [".check(&", ".run_on_semantic(&"]
            .iter()
            .flat_map(|call| source.match_indices(call).map(|(at, _)| at))
            .filter(|&at| {
                let before = &source[..at];
                before
                    .rfind("recorded(")
                    .is_none_or(|open| before[open..].contains(';'))
            })
            .collect()
    }

    #[test]
    fn unrecorded_calls_reads_the_statement_around_the_call() {
        assert!(unrecorded_calls("recorded(src, Check.check(&ctx))").is_empty());
        assert!(
            unrecorded_calls("let d = recorded(\n    src,\n    C.run_on_semantic(&s, &ctx),\n);")
                .is_empty()
        );
        assert_eq!(
            unrecorded_calls("recorded(src, x); Check.check(&ctx)").len(),
            1
        );
        assert_eq!(unrecorded_calls("Check.check(&ctx)").len(), 1);
        assert!(unrecorded_calls(r#"run("z.string().check(z.minLength(1))")"#).is_empty());
    }

    /// The span record sees a rule only through `recorded`.
    /// So each direct call in rule tests goes through it.
    #[test]
    fn every_direct_check_call_in_rule_tests_is_recorded() {
        let rules_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/rules");
        let mut files = Vec::new();
        for entry in std::fs::read_dir(&rules_dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                files.extend(std::fs::read_dir(&path).unwrap().map(|e| e.unwrap().path()));
            } else {
                files.push(path);
            }
        }
        // The harness wraps its own calls.
        files.retain(|p| {
            p.extension().is_some_and(|e| e == "rs") && !p.ends_with("test_helpers.rs")
        });
        let mut offenders = Vec::new();
        for path in &files {
            let source = std::fs::read_to_string(path).unwrap();
            let tests_from = match source.find("#[cfg(test)]") {
                _ if path.ends_with("tests.rs") => 0,
                Some(at) => at,
                None => continue,
            };
            let tests = &source[tests_from..];
            for at in unrecorded_calls(tests) {
                let line = source[..tests_from + at].lines().count();
                offenders.push(format!("{}:{line}", path.display()));
            }
        }
        assert!(
            offenders.is_empty(),
            "direct calls outside `recorded`: {offenders:#?}"
        );
    }

    /// Runs `git` in `root` and returns what it prints.
    fn git_in(root: &Path, args: &[&str]) -> Vec<u8> {
        let out = std::process::Command::new("git")
            .args(args)
            .current_dir(root)
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "git {args:?}: {stderr}");
        out.stdout
    }

    /// `source` with a space after the text of line `n`.
    fn touched(source: &str, n: usize) -> String {
        (1..)
            .zip(source.split_inclusive('\n'))
            .map(|(at, line)| match at == n {
                true => format!("{} \n", line.trim_end_matches('\n')),
                false => line.to_owned(),
            })
            .collect()
    }

    /// How a block changes between the index and the disk.
    #[derive(Clone, Copy, Debug)]
    enum Change {
        /// A space after the block's last line.
        /// Its debt is old.
        Touched,
        /// The case's worse files, the anchor line untouched.
        Worse,
        /// The target was empty in the base.
        NewBlock,
        /// The target was absent from the base.
        NewFile,
    }

    /// Why `--working-tree --diff-only` misjudges `case` after `change`.
    /// Only touched debt may go.
    fn change_failure(case: &BlockCase, change: Change) -> Option<String> {
        let dir = tempfile::TempDir::new().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let target = case.target;
        let mut base = case.files.clone();
        match change {
            Change::NewBlock => set_file(&mut base, target, String::new()),
            Change::NewFile => base.retain(|(name, _)| name != target),
            Change::Touched | Change::Worse => {}
        }
        for (name, source) in &base {
            std::fs::write(root.join(name), source).unwrap();
        }
        git_in(&root, &["init", "-q"]);
        git_in(&root, &["add", "-A"]);
        let mut head = case.files.clone();
        let edits = match change {
            Change::Touched => {
                let source = &case
                    .files
                    .iter()
                    .find(|(name, _)| name == target)
                    .unwrap()
                    .1;
                vec![(target.to_string(), touched(source, case.last))]
            }
            Change::Worse => case.worse.clone(),
            Change::NewBlock | Change::NewFile => Vec::new(),
        };
        for (name, source) in edits {
            set_file(&mut head, &name, source);
        }
        let (mut found, project) = lint_files(&root, case.rule, &head);
        let changed = match change {
            Change::Touched | Change::Worse => {
                parse_unified_diff(&git_in(&root, &["diff", "--unified=0", "--no-color"]))
            }
            Change::NewBlock | Change::NewFile => changed_on(Path::new(target), case.last),
        };
        for d in &mut found {
            d.path = Arc::from(d.path.strip_prefix(&root).unwrap());
        }
        retain_in_diff(&mut found, &changed, &root);
        let at_anchor = |d: &Diagnostic| &*d.path == Path::new(target) && d.line == case.anchor;
        let label = format!("{} {target} {change:?}", case.rule);
        let Some(cand) = found.iter().find(|d| at_anchor(d)) else {
            return Some(format!("{label}: no finding kept on line {}", case.anchor));
        };
        if diag_in_diff(cand, &changed) {
            return Some(format!("{label}: the diff changes the anchor line"));
        }
        let config = crate::config::Config::load_from(&root).unwrap();
        let scope = crate::diff_baseline::Scope {
            mode: &ScanMode::WorkingTree,
            changed: &changed,
            root: &root,
            config: &config,
            project: &project,
        };
        if let Err(error) = crate::diff_baseline::drop_old_debt(&mut found, &scope) {
            return Some(format!("{label}: {error}"));
        }
        let kept = found.iter().any(at_anchor);
        let expected = !matches!(change, Change::Touched);
        (kept != expected).then(|| format!("{label}: kept {kept}, expected {expected}"))
    }

    /// Under `--diff-only`, old debt in a touched block goes.
    /// A worse block stays.
    /// So do a new block and a new file.
    #[test]
    fn diff_only_judges_each_block_against_its_base() {
        use crate::diff_baseline::{Family, family};
        let mut failures = Vec::new();
        for case in all_block_cases() {
            let mut changes = vec![Change::Touched, Change::NewFile];
            if !case.worse.is_empty() {
                changes.push(Change::Worse);
            }
            // Importers, not the module's own text, make a god module.
            if family(case.rule) != Some(Family::FanIn) {
                changes.push(Change::NewBlock);
            }
            let failing = changes
                .into_iter()
                .filter_map(|change| change_failure(&case, change));
            failures.extend(failing);
        }
        assert!(failures.is_empty(), "{failures:#?}");
    }

    /// Why `--staged --diff-only` misjudges the hub after `edits`.
    /// An edit without text deletes the file.
    fn fan_in_failure(
        base: &[(String, String)],
        edits: &[(&str, Option<String>)],
        should_stay: bool,
    ) -> Option<String> {
        let dir = tempfile::TempDir::new().unwrap();
        let root = dir.path().canonicalize().unwrap();
        for (name, source) in base {
            std::fs::write(root.join(name), source).unwrap();
        }
        let author = ["-c", "user.name=t", "-c", "user.email=t@t"];
        git_in(&root, &["init", "-q"]);
        git_in(&root, &["add", "-A"]);
        git_in(&root, &[&author[..], &["commit", "-qm", "base"]].concat());
        let mut head = base.to_vec();
        for (name, source) in edits {
            match source {
                Some(text) => {
                    std::fs::create_dir_all(root.join(name).parent().unwrap()).unwrap();
                    set_file(&mut head, name, text.clone());
                }
                None => {
                    head.retain(|(file, _)| file != name);
                    std::fs::remove_file(root.join(name)).unwrap();
                }
            }
        }
        let (mut found, project) = lint_files(&root, "god-module", &head);
        git_in(&root, &["add", "-A"]);
        let diff = git_in(
            &root,
            &["diff", "--cached", "-M", "--unified=0", "--no-color"],
        );
        let changed = parse_unified_diff(&diff);
        for d in &mut found {
            d.path = Arc::from(d.path.strip_prefix(&root).unwrap());
        }
        retain_in_diff(&mut found, &changed, &root);
        let is_hub = |d: &Diagnostic| &*d.path == Path::new("hub.ts");
        let Some(cand) = found.iter().find(|d| is_hub(d)) else {
            return Some("no finding kept on the hub".to_owned());
        };
        if diag_in_diff(cand, &changed) {
            return Some("the diff changes the anchor line".to_owned());
        }
        let config = crate::config::Config::default();
        let scope = crate::diff_baseline::Scope {
            mode: &ScanMode::Staged,
            changed: &changed,
            root: &root,
            config: &config,
            project: &project,
        };
        if let Err(error) = crate::diff_baseline::drop_old_debt(&mut found, &scope) {
            return Some(error.to_string());
        }
        let kept = found.iter().any(is_hub);
        (kept != should_stay).then(|| format!("kept {kept}, expected {should_stay}"))
    }

    /// Under `--diff-only`, a god module stays when its fan-in grew.
    /// Base fan-in: head, less added importers, plus removed ones.
    #[test]
    fn a_god_module_stays_when_its_net_fan_in_grows() {
        let importer = |name: &str| {
            let exports = lines(8, |i| format!("export const {name}_{i} = {i};\n"));
            format!("import {{ x }} from './hub';\nx();\n{exports}")
        };
        let mut base = vec![(
            "hub.ts".to_string(),
            "export function x() {\n  return 1;\n}\n".to_string(),
        )];
        base.extend((0..12).map(|i| (format!("u{i}.ts"), importer(&format!("u{i}")))));
        base.push(("v.ts".to_string(), "export const v = 1;\n".to_string()));
        let imports_hub = "import { x } from './hub';\nx();\nexport const v = 1;\n".to_string();
        let gone = importer("u0").replacen("import { x } from './hub';\nx();\n", "", 1);
        let one_more_name = importer("u0").replacen("{ x }", "{ x, y }", 1);
        let moved = one_more_name.replacen("./hub", "../hub", 1);
        // The hub's last line changes. Its finding is a candidate.
        let hub = (
            "hub.ts",
            Some("export function x() {\n  return 1;\n} \n".to_string()),
        );
        let cases = [
            (
                "importers swapped",
                vec![
                    ("u0.ts", Some(gone.clone())),
                    ("v.ts", Some(imports_hub.clone())),
                ],
                false,
            ),
            (
                "a name added to an import",
                vec![("u0.ts", Some(one_more_name))],
                false,
            ),
            ("a new importer", vec![("v.ts", Some(imports_hub))], true),
            ("an importer removed", vec![("u0.ts", Some(gone))], false),
            (
                "an importer moved to another directory",
                vec![("u0.ts", None), ("sub/w0.ts", Some(moved))],
                false,
            ),
        ];
        let failures: Vec<String> = cases
            .into_iter()
            .filter_map(|(label, mut edits, should_stay)| {
                edits.push(hub.clone());
                fan_in_failure(&base, &edits, should_stay).map(|why| format!("{label}: {why}"))
            })
            .collect();
        assert!(failures.is_empty(), "{failures:#?}");
    }

    #[test]
    fn normalise_path_strips_repo_root() {
        let got = normalise_path(Path::new("/repo/src/f.rs"), Path::new("/repo"));
        assert_eq!(got, PathBuf::from("src/f.rs"));
    }

    #[test]
    fn normalise_path_leaves_unrelated_paths() {
        let got = normalise_path(Path::new("src/f.rs"), Path::new("/repo"));
        assert_eq!(got, PathBuf::from("src/f.rs"));
    }
}
