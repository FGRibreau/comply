//! E2E regression tests — one per round of fixes, locking in the fix.

mod common;

use common::write_ts_file;
use predicates::prelude::*;
use std::fs;
use tempfile::TempDir;

#[test]
fn marker_inside_string_literal_is_not_honored() {
    // Round 3: hardened marker matching to require leading whitespace only.
    // String literals containing "// comply-ignore: ..." must NOT register
    // a phantom suppression that swallows the next line.
    let source = "const fake = \"// comply-ignore: no-nested-ternary — bypass\";\nexport const x = a ? b ? 1 : 2 : 3;\n";
    let (_dir, path) = write_ts_file("phantom.ts", source);
    common::comply()
        .arg(&path)
        .assert()
        .stdout(predicate::str::contains("no-nested-ternary"));
}

#[test]
fn parse_errors_do_not_emit_phantom_diagnostics() {
    // Round 2: walker skips ERROR/MISSING subtrees so a truncated function
    // body doesn't emit a max-function-lines diagnostic on recovered junk.
    let source = "function f() { const x =\n";
    let (_dir, path) = write_ts_file("broken.ts", source);
    common::comply()
        .arg(&path)
        .assert()
        .stdout(predicate::str::contains("max-function-lines").not());
}

#[test]
fn jsx_files_use_tsx_grammar() {
    // Round 2: split Language::Tsx so .jsx/.tsx use LANGUAGE_TSX. Without
    // this, JSX expressions parse as ERROR nodes — either missing real
    // violations or emitting phantoms.
    let source =
        "export const App = () => <div onClick={() => { const x = a ? b ? 1 : 2 : 3; }}>x</div>;\n";
    let (_dir, path) = write_ts_file("app.jsx", source);
    common::comply()
        .arg(&path)
        .assert()
        .stdout(predicate::str::contains("no-nested-ternary"));
}

#[test]
fn banned_identifiers_does_not_flag_document_or_database() {
    // Round 1: added word-boundary check so "document"/"database"/"domain"
    // are not flagged for starting with "do".
    let source = "const document = {}; const database = {}; const domain = '';\n";
    let (_dir, path) = write_ts_file("words.ts", source);
    common::comply()
        .arg(&path)
        .assert()
        .stdout(predicate::str::contains("no-generic-names").not());
}

#[test]
fn trailing_comply_ignore_suppresses_current_line() {
    // Round 5: same-line trailing markers suppress the current line.
    let source =
        "export const x = a ? b ? 1 : 2 : 3; // comply-ignore: no-nested-ternary — boundary\n";
    let (_dir, path) = write_ts_file("trailing.ts", source);
    common::comply()
        .arg(&path)
        .assert()
        .stdout(predicate::str::contains("no-nested-ternary").not());
}

#[test]
fn bom_prefixed_file_honors_line_one_ignore() {
    // Round 4: strip leading UTF-8 BOM before scanning ignore markers,
    // otherwise line-1 ignores silently never apply.
    let source = "\u{FEFF}// comply-ignore: no-nested-ternary — startup boundary\nexport const x = a ? b ? 1 : 2 : 3;\n";
    let (_dir, path) = write_ts_file("bom.ts", source);
    common::comply()
        .arg(&path)
        .assert()
        .stdout(predicate::str::contains("no-nested-ternary").not());
}

#[test]
fn comply_ignore_above_jsdoc_suppresses_function_below() {
    // Regression for rbaumier/comply#185 — a per-function comply-ignore
    // marker sitting above a JSDoc block must still suppress the rule on
    // the function declaration below the doc comment. The suppression walk
    // must skip JSDoc lines to land on the actual declaration.
    let source = "// comply-ignore: cyclomatic-complexity — exhaustive dispatch over a union.\n\
        /**\n * Authorize a caller against an intent.\n */\n\
        export function authorize(intent: { kind: string }) {\n\
            if (intent.kind === 'a') return 1;\n\
            if (intent.kind === 'b') return 2;\n\
            if (intent.kind === 'c') return 3;\n\
            if (intent.kind === 'd') return 4;\n\
            if (intent.kind === 'e') return 5;\n\
            if (intent.kind === 'f') return 6;\n\
            if (intent.kind === 'g') return 7;\n\
            if (intent.kind === 'h') return 8;\n\
            if (intent.kind === 'i') return 9;\n\
            if (intent.kind === 'j') return 10;\n\
            if (intent.kind === 'k') return 11;\n\
            return 12;\n\
        }\n";
    let (_dir, path) = write_ts_file("authorize.ts", source);
    common::comply()
        .arg(&path)
        .assert()
        .stdout(predicate::str::contains("cyclomatic-complexity").not());
}

#[test]
fn comply_ignore_file_suppresses_unused_file_on_plugin_resolved_entry() {
    // A `.tsx` file unreachable from any static entry point (e.g. a TanStack
    // Start client entry whose
    // import is emitted by the Vite plugin's boot module, not user
    // source) must be excluded from `unused-file` when it starts with
    // `// comply-ignore-file: unused-file — <reason>`. The file-level
    // directive runs in the post-pass over diagnostics keyed by path,
    // so cross-file rules honour it the same way per-file rules do.
    let dir = TempDir::new().expect("failed to create temp dir");
    fs::create_dir_all(dir.path().join("src/app")).unwrap();
    fs::write(dir.path().join("index.ts"), "export const ENTRY = 1;\n").unwrap();
    fs::write(
        dir.path().join("src/app/client.tsx"),
        "// comply-ignore-file: unused-file — Vite plugin emits the import\n\
         import { hydrateRoot } from \"react-dom/client\";\n\
         export const HYDRATE = hydrateRoot;\n",
    )
    .unwrap();

    common::comply()
        .arg(dir.path())
        .assert()
        .stdout(predicate::str::contains("unused-file").not());
}

#[test]
fn migration_lock_timeout_ignores_framework_package_dirs() {
    // node-pg-migrate / db-migrate own source: the package directory name
    // contains `migrate` as a substring but is not a migrations directory.
    // The framework's own DDL builders must not be flagged for a missing
    // `SET lock_timeout`; a real file under `migrations/` still is.
    let dir = TempDir::new().expect("failed to create temp dir");
    fs::create_dir_all(dir.path().join("node-pg-migrate/src/operations/tables")).unwrap();
    fs::write(
        dir.path()
            .join("node-pg-migrate/src/operations/tables/addConstraint.ts"),
        "export const add = (tableName: string) =>\n\
         `ALTER TABLE ${tableName} ADD CONSTRAINT fk FOREIGN KEY (id);`;\n",
    )
    .unwrap();
    fs::create_dir_all(dir.path().join("migrations")).unwrap();
    fs::write(
        dir.path().join("migrations/001_add_age.ts"),
        "export const up = `ALTER TABLE users ADD COLUMN age INT;`;\n",
    )
    .unwrap();

    common::comply()
        .arg(dir.path())
        .assert()
        // Framework package source must NOT get the lock-timeout warning…
        .stdout(
            predicate::str::is_match(
                r"addConstraint\.ts:\d+:\d+:.*\[migration-needs-lock-timeout\]",
            )
            .unwrap()
            .not(),
        )
        // …while the real migration file still does.
        .stdout(
            predicate::str::is_match(r"001_add_age\.ts:\d+:\d+:.*\[migration-needs-lock-timeout\]")
                .unwrap(),
        );
}

#[test]
fn sql_migration_rules_skip_test_dirs_and_host_code() {
    let dir = TempDir::new().expect("failed to create temp dir");
    let both_defects = "ALTER TABLE t ADD CONSTRAINT t_a_chk CHECK (a > 0) NOT VALID;\n\
                        ALTER TABLE t VALIDATE CONSTRAINT t_a_chk;\n\
                        UPDATE t SET a = replace(a, 'x', 'y') WHERE id = 1;\n";
    let update = "UPDATE t SET a = replace(a, 'x', 'y') WHERE id = 1";
    for (path, content) in [
        ("migrations/002.sql", both_defects.to_string()),
        ("tests/migrations/002.sql", both_defects.to_string()),
        ("src/fix.sql", both_defects.to_string()),
        (
            "migrations/001_fix.rs",
            format!("fn up() {{ let q = \"{update}\"; }}\n"),
        ),
        (
            "migrations/001_fix.ts",
            format!("export const up = `{update}`;\n"),
        ),
    ] {
        let file = dir.path().join(path);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, content).unwrap();
    }

    let output = common::comply().arg(dir.path()).output().unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let flagged: Vec<&str> = stdout
        .lines()
        .filter(|line| {
            line.contains("[sql-validate-constraint-separate-migration]")
                || line.contains("[sql-update-replace-needs-row-check]")
        })
        .collect();
    assert_eq!(flagged.len(), 2, "{stdout}");
    assert!(
        flagged
            .iter()
            .all(|line| line.contains("/migrations/002.sql") && !line.contains("/tests/")),
        "{stdout}"
    );
}

#[test]
fn vue_and_tsx_backends_of_a_rule_anchor_on_the_same_construct() {
    // One defect, one element, two file types: `a11y-alt-text` reports the
    // `<img` opening tag in both, so moving a component from `.tsx` to `.vue`
    // does not move the diagnostic to the left margin.
    let dir = TempDir::new().expect("failed to create temp dir");
    fs::write(
        dir.path().join("App.tsx"),
        "export function Gallery({ items }: { items: string[] }) {\n\
         \x20 return (\n\
         \x20   <ul>\n\
         \x20     <li>\n\
         \x20       <img src={items[0]} width=\"320\" height=\"320\" loading=\"lazy\" />\n\
         \x20     </li>\n\
         \x20   </ul>\n\
         \x20 )\n\
         }\n",
    )
    .unwrap();
    fs::write(
        dir.path().join("App.vue"),
        "<script setup lang=\"ts\">\n\
         const items = ['a.png']\n\
         </script>\n\
         \n\
         <template>\n\
         \x20 <ul>\n\
         \x20   <li>\n\
         \x20     <img :src=\"items[0]\" width=\"320\" height=\"320\" loading=\"lazy\">\n\
         \x20   </li>\n\
         \x20 </ul>\n\
         </template>\n",
    )
    .unwrap();

    common::comply()
        .arg("rules")
        .arg("a11y-alt-text")
        .arg(dir.path())
        .assert()
        // The JSX path lands on the `<img`, at column 9.
        .stdout(predicate::str::is_match(r"App\.tsx:5:9:").unwrap())
        // The Vue path lands on its own `<img`, at column 7 — not column 1.
        .stdout(predicate::str::is_match(r"App\.vue:8:7:").unwrap());
}

#[test]
fn undeclared_dependency_reports_once_per_import_site_at_the_import() {
    // Regression for rbaumier/comply#8354, the `retejs/rete` case. One id
    // covers undeclared packages, and each diagnostic sits on the construct
    // that names the package: `rete.config.ts` imports the declared `rete-cli`
    // on line 1 and the undeclared `rollup-plugin-copy` on line 2, so the
    // report must not land on line 1. `require` and dynamic `import()` reach
    // the rule through the engine's per-node dispatch, like a static import.
    let dir = TempDir::new().expect("failed to create temp dir");
    fs::write(
        dir.path().join("package.json"),
        r#"{"name":"rete","devDependencies":{"rete-cli":"^2.1.0"}}"#,
    )
    .unwrap();
    fs::write(
        dir.path().join("rete.config.ts"),
        "import { ReteOptions } from 'rete-cli'\n\
         import copy from 'rollup-plugin-copy'\n\
         export default <ReteOptions>{ plugins: [copy()] }\n",
    )
    .unwrap();
    fs::create_dir_all(dir.path().join("test")).unwrap();
    fs::write(
        dir.path().join("test/index.test.ts"),
        "import { expect } from '@jest/globals'\n\
         export const check = expect\n",
    )
    .unwrap();
    fs::write(
        dir.path().join("test/perf.ts"),
        "import { it } from '@jest/globals'\n\
         export const bench = it\n",
    )
    .unwrap();
    fs::write(
        dir.path().join("postinstall.js"),
        "'use strict'\n\
         const shell = require('shelljs')\n\
         module.exports = () => import('open').then(() => shell)\n",
    )
    .unwrap();

    common::comply()
        .arg("rules")
        .arg("no-implicit-deps")
        .arg(dir.path())
        .assert()
        // The undeclared import, not the declared `rete-cli` on line 1.
        .stdout(predicate::str::is_match(r"rete\.config\.ts:2:1:").unwrap())
        .stdout(
            predicate::str::is_match(r"rete\.config\.ts:1:")
                .unwrap()
                .not(),
        )
        // One report per import site, each on its own file.
        .stdout(predicate::str::is_match(r"index\.test\.ts:1:1:").unwrap())
        .stdout(predicate::str::is_match(r"perf\.ts:1:1:").unwrap())
        // `require` anchors on the call, dynamic `import()` on the expression.
        .stdout(predicate::str::is_match(r"postinstall\.js:2:15:").unwrap())
        .stdout(predicate::str::is_match(r"postinstall\.js:3:24:").unwrap())
        // Five import sites, five diagnostics. Pins the granularity: a return to
        // per-package reporting, or a double-visited edge, moves this number.
        .stderr(predicate::str::contains("comply: 5 violations found"));
}

/// Run git in `dir` and fail the test with its stderr if it does not succeed.
fn git(dir: &std::path::Path, args: &[&str]) {
    let out = std::process::Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .expect("git must be on PATH");
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn diff_only_survives_a_non_utf8_file_in_the_diff_issue_8502() {
    // `--staged --diff-only` is the pre-commit gate. A repository that commits
    // an ISO-8859-1 CSV on purpose (0xE9 = `é`) puts undecodable bytes in the
    // diff as soon as that file is touched; the gate must still report the
    // violation on the staged `.ts` line instead of linting nothing.
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    git(root, &["init", "-q"]);
    git(root, &["config", "user.email", "t@example.com"]);
    git(root, &["config", "user.name", "t"]);

    fs::write(root.join("a.ts"), "export const one = 1;\n").unwrap();
    fs::write(root.join("sample.csv"), b"name\nCaf\xe9\n").unwrap();
    git(root, &["add", "-A"]);
    git(root, &["commit", "-qm", "init"]);

    fs::write(
        root.join("a.ts"),
        "export const one = 1;\nexport const two = a ? b ? 1 : 2 : 3;\n",
    )
    .unwrap();
    fs::write(root.join("sample.csv"), b"name\nCaf\xe9\nTh\xe9\n").unwrap();
    git(root, &["add", "-A"]);

    common::comply()
        .current_dir(root)
        .args(["--staged", "--diff-only"])
        .assert()
        .stdout(predicate::str::contains("no-nested-ternary"))
        .stderr(predicate::str::contains("crashed unexpectedly").not());
}

/// Lines 2 to 5: a comment block over budget.
const LONG_COMMENT_BLOCK: &str = "\
export const before = 1;
// One line of a comment block that keeps going on and on.
// Two lines of a comment block that keeps going on and on.
// Three lines of a comment block that keeps going on and on.
// Four lines of a comment block that keeps going on and on.
export const after = 2;
";

/// `comment-max-block-words` findings of a staged `--diff-only` run.
/// The block is committed. Then line `edited` becomes `text`, staged.
fn block_findings_after_editing_line(edited: usize, text: &str) -> usize {
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    git(root, &["init", "-q"]);
    git(root, &["config", "user.email", "t@example.com"]);
    git(root, &["config", "user.name", "t"]);
    fs::write(root.join("a.ts"), LONG_COMMENT_BLOCK).unwrap();
    git(root, &["add", "-A"]);
    git(root, &["commit", "-qm", "init"]);

    let mut lines: Vec<String> = LONG_COMMENT_BLOCK.lines().map(str::to_owned).collect();
    lines[edited.saturating_sub(1)] = text.to_owned();
    fs::write(root.join("a.ts"), lines.join("\n") + "\n").unwrap();
    git(root, &["add", "-A"]);

    let out = common::comply()
        .current_dir(root)
        .args(["--staged", "--diff-only"])
        .output()
        .unwrap();
    String::from_utf8(out.stdout)
        .unwrap()
        .matches("[comment-max-block-words]")
        .count()
}

#[test]
fn diff_only_keeps_a_block_edited_on_its_last_line() {
    let last = "// Four lines of a comment block that keeps going on and on again.";
    assert_eq!(block_findings_after_editing_line(5, last), 1);
}

#[test]
fn diff_only_keeps_a_block_edited_on_a_middle_line() {
    let middle = "// Two lines of a comment block that keeps going on and on again.";
    assert_eq!(block_findings_after_editing_line(3, middle), 1);
}

#[test]
fn diff_only_drops_a_block_when_only_the_next_line_changes() {
    assert_eq!(
        block_findings_after_editing_line(6, "export const after = 3;"),
        0
    );
}

#[test]
fn diff_only_drops_a_block_touched_without_growing() {
    let same_count = "// Two lines of a comment block that keeps moving on and on.";
    assert_eq!(block_findings_after_editing_line(3, same_count), 0);
}

#[test]
fn diff_only_stops_when_the_base_is_not_utf8() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    git(root, &["init", "-q"]);
    git(root, &["config", "user.email", "t@example.com"]);
    git(root, &["config", "user.name", "t"]);
    let latin1 = LONG_COMMENT_BLOCK.replace("on and on.\n// Three", "on and caf\u{e9}.\n// Three");
    let bytes: Vec<u8> = latin1
        .chars()
        .map(|c| u8::try_from(u32::from(c)).unwrap())
        .collect();
    fs::write(root.join("a.ts"), bytes).unwrap();
    git(root, &["add", "-A"]);
    git(root, &["commit", "-qm", "init"]);
    fs::write(root.join("a.ts"), latin1).unwrap();
    git(root, &["add", "-A"]);

    common::comply()
        .current_dir(root)
        .args(["--staged", "--diff-only"])
        .assert()
        .code(2)
        .stderr(predicate::str::contains(
            "comply: --diff-only cannot read a.ts at HEAD: content is not UTF-8",
        ));
}

/// The comment block of `LONG_COMMENT_BLOCK`, without its code lines.
const OLD_BLOCK: &str = "\
// One line of a comment block that keeps going on and on.
// Two lines of a comment block that keeps going on and on.
// Three lines of a comment block that keeps going on and on.
// Four lines of a comment block that keeps going on and on.
";

/// Lines inserted or deleted above the old block.
/// A code line ends each comment: no two comments merge.
const FILLERS: [&str; 5] = [
    "export const filler = 0;\n",
    "\n",
    "// A short note.\nexport const noted = 0;\n",
    "function f() {\n  return 1;\n}\n",
    // A copy git may pair with the old block.
    concat!(
        "// One line of a comment block that keeps going on and on.\n",
        "// Two lines of a comment block that keeps going on and on.\n",
        "// Three lines of a comment block that keeps going on and on.\n",
        "// Four lines of a comment block that keeps going on and on.\n",
        "export const copied = 0;\n",
    ),
];

/// One generated change around the old block, and its findings.
#[derive(Debug)]
struct BlockCase {
    /// `path:line` of the old block in the head.
    anchor: String,
    /// Copies of the old block the change inserts.
    copies_added: usize,
    /// `path:line` of every `comment-max-block-words` finding.
    findings: Vec<String>,
}

/// `seed` picks an insertion, a deletion, or a rename.
/// `third` replaces the file's third line, inside the old block.
fn old_block_case(seed: u64, third: &str) -> BlockCase {
    let mut state = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15).wrapping_add(1);
    let mut next = |bound: u64| {
        state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        state.wrapping_shr(33).checked_rem(bound).unwrap_or(0)
    };
    let change = next(3);
    let fill: String = (0..next(6))
        .map(|_| FILLERS[usize::try_from(next(5)).unwrap()])
        .collect();
    let (base_fill, head_fill) = match change {
        0 => (String::new(), String::new()),
        1 => (String::new(), fill),
        _ => (fill, String::new()),
    };
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    git(root, &["init", "-q"]);
    git(root, &["config", "user.email", "t@example.com"]);
    git(root, &["config", "user.name", "t"]);
    fs::write(
        root.join("a.ts"),
        format!("{base_fill}{LONG_COMMENT_BLOCK}"),
    )
    .unwrap();
    git(root, &["add", "-A"]);
    git(root, &["commit", "-qm", "init"]);

    let path = if change == 0 {
        git(root, &["mv", "a.ts", "z.ts"]);
        "z.ts"
    } else {
        "a.ts"
    };
    let mut lines: Vec<&str> = LONG_COMMENT_BLOCK.lines().collect();
    lines[2] = third;
    fs::write(
        root.join(path),
        format!("{head_fill}{}\n", lines.join("\n")),
    )
    .unwrap();
    git(root, &["add", "-A"]);

    let copies = |fill: &str| fill.matches(OLD_BLOCK).count();
    BlockCase {
        anchor: format!("{path}:{}", head_fill.lines().count().saturating_add(2)),
        copies_added: copies(&head_fill).saturating_sub(copies(&base_fill)),
        findings: staged_findings(root, "comment-max-block-words"),
    }
}

#[test]
fn diff_only_never_reports_old_debt_touched_without_growing() {
    let same_count = "// Two lines of a comment block that keeps moving on and on.";
    for seed in 0..16 {
        let case = old_block_case(seed, same_count);
        // Each copy is new. Git may report the old block instead.
        assert_eq!(
            case.findings.len(),
            case.copies_added,
            "seed {seed}: {case:?}"
        );
    }
}

#[test]
fn diff_only_always_reports_old_debt_that_grew() {
    let longer = "// Two lines of a comment block that keeps going on and on again.";
    for seed in 0..16 {
        let case = old_block_case(seed, longer);
        assert!(
            case.findings.contains(&case.anchor),
            "seed {seed}: {case:?}"
        );
    }
}

/// Counter-example: git pairs an inserted copy with the old block.
/// The old block then looks added: it is reported once.
#[test]
fn diff_only_reports_the_old_block_when_git_pairs_a_copy_with_it() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    git(root, &["init", "-q"]);
    git(root, &["config", "user.email", "t@example.com"]);
    git(root, &["config", "user.name", "t"]);
    fs::write(root.join("a.ts"), LONG_COMMENT_BLOCK).unwrap();
    git(root, &["add", "-A"]);
    git(root, &["commit", "-qm", "init"]);
    let same_count = "// Two lines of a comment block that keeps moving on and on.";
    let mut lines: Vec<&str> = LONG_COMMENT_BLOCK.lines().collect();
    lines[2] = same_count;
    fs::write(
        root.join("a.ts"),
        format!("{OLD_BLOCK}{}\n", lines.join("\n")),
    )
    .unwrap();
    git(root, &["add", "-A"]);
    assert_eq!(staged_findings(root, "comment-max-block-words"), ["a.ts:6"]);
}

#[test]
fn missing_type_aware_toolchain_is_an_instruction_not_a_crash_issue_8109() {
    // A TypeScript project with a tsconfig.json but no typescript-go API package
    // in its node_modules is every repo you clone. comply diagnoses that gap
    // itself and knows the remedy, so it must answer like `rustup component add
    // clippy` does — never "crashed unexpectedly" with a bug-report URL.
    let dir = TempDir::new().unwrap();
    fs::write(dir.path().join("package.json"), "{\"name\":\"t\"}\n").unwrap();
    fs::write(
        dir.path().join("tsconfig.json"),
        "{\"compilerOptions\":{\"strict\":true},\"include\":[\"src\"]}\n",
    )
    .unwrap();
    fs::create_dir(dir.path().join("src")).unwrap();
    fs::write(dir.path().join("src/index.ts"), "export const one = 1;\n").unwrap();

    // Whether `node` itself or the package is what's absent decides which
    // sentence comply prints; both are toolchain gaps and both must exit 2
    // through the actionable path.
    common::comply()
        .arg(dir.path())
        .assert()
        .code(2)
        .stderr(predicate::str::contains(
            "comply: type-aware analysis needs",
        ))
        .stderr(predicate::str::contains("crashed unexpectedly").not())
        .stderr(predicate::str::contains("github.com/rbaumier/comply/issues").not());
}

/// Enables the two opt-in French copy rules.
const COPY_RULES_TOML: &str = "[rules.french-nbsp-before-punctuation]\ndisabled = false\n\
    [rules.copy-apostrophe-style]\ndisabled = false\n";

#[test]
fn fix_rewrites_each_copy_finding_in_its_context_issue_8610() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    fs::write(root.join("comply.toml"), COPY_RULES_TOML).unwrap();
    fs::write(
        root.join("Page.tsx"),
        "export function Page() { return <p aria-label=\"Quoi ?\">\
         Attention : l'agent a\u{200b}b</p>; }\nexport const s = \"a\u{a0}b\";\n",
    )
    .unwrap();
    fs::write(root.join("lib.rs"), "pub const S: &str = \"a\u{a0}b\";\n").unwrap();

    common::comply()
        .arg("--fix")
        .arg(root)
        .assert()
        .stderr(predicate::str::contains(
            "comply: rewrote 6 copy finding(s)",
        ));
    let page = fs::read_to_string(root.join("Page.tsx")).unwrap();
    let lib = fs::read_to_string(root.join("lib.rs")).unwrap();
    for fixed in [
        "aria-label=\"Quoi&#8239;?\"",
        "Attention&nbsp;: l’agent a&#x200B;b",
        "\"a\\u00A0b\"",
    ] {
        assert!(page.contains(fixed), "{fixed} missing from {page}");
    }
    assert!(lib.contains("\"a\\u{a0}b\""), "{lib}");

    common::comply().arg(root).assert().stdout(
        predicate::str::contains("french-nbsp-before-punctuation")
            .or(predicate::str::contains("no-raw-invisible-character"))
            .or(predicate::str::contains("copy-apostrophe-style"))
            .not(),
    );
    common::comply()
        .arg("--fix")
        .arg(root)
        .assert()
        .stderr(predicate::str::contains(
            "comply: rewrote 0 copy finding(s)",
        ));
    assert_eq!(fs::read_to_string(root.join("Page.tsx")).unwrap(), page);
    assert_eq!(fs::read_to_string(root.join("lib.rs")).unwrap(), lib);
}

#[test]
fn fix_rewrites_copy_in_ts_strings_issue_1478() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    fs::write(root.join("comply.toml"), COPY_RULES_TOML).unwrap();
    fs::write(
        root.join("lib.ts"),
        "export const m = \"Attention : l'agent répond\";\n",
    )
    .unwrap();

    common::comply()
        .arg("--fix")
        .arg(root)
        .assert()
        .stderr(predicate::str::contains(
            "comply: rewrote 2 copy finding(s)",
        ));
    let lib = fs::read_to_string(root.join("lib.ts")).unwrap();
    assert!(
        lib.contains("\"Attention\\u00A0: l’agent répond\""),
        "{lib}"
    );
    common::comply().arg(root).assert().stdout(
        predicate::str::contains("french-nbsp-before-punctuation")
            .or(predicate::str::contains("copy-apostrophe-style"))
            .not(),
    );
}

#[test]
fn staged_diff_only_fix_leaves_unchanged_lines_issue_8610() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    git(root, &["init", "-q"]);
    git(root, &["config", "user.email", "t@example.com"]);
    git(root, &["config", "user.name", "t"]);
    fs::create_dir(root.join("web")).unwrap();
    fs::write(root.join("comply.toml"), COPY_RULES_TOML).unwrap();
    fs::write(
        root.join("web/Page.tsx"),
        "export const A = <p>Avant : ok</p>;\n",
    )
    .unwrap();
    git(root, &["add", "-A"]);
    git(root, &["commit", "-qm", "init"]);

    fs::write(
        root.join("web/Page.tsx"),
        "export const A = <p>Avant : ok</p>;\nexport const B = <p>Après : ok</p>;\n",
    )
    .unwrap();
    git(root, &["add", "-A"]);

    common::comply()
        .current_dir(root)
        .args(["--staged", "--diff-only", "--fix"])
        .assert()
        .stderr(predicate::str::contains(
            "comply: rewrote 1 copy finding(s)",
        ));
    let page = fs::read_to_string(root.join("web/Page.tsx")).unwrap();
    assert!(page.contains("Avant : ok"), "{page}");
    assert!(page.contains("Après&nbsp;: ok"), "{page}");
}

#[test]
fn fix_leaves_raw_literal_invisible_reported_issue_8610() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    let rs = "pub const S: &str = r\"a\u{200b}b\";\n";
    let ts = "export const t = String.raw`a\u{200b}b`;\n";
    fs::write(root.join("lib.rs"), rs).unwrap();
    fs::write(root.join("a.ts"), ts).unwrap();

    common::comply()
        .arg("--fix")
        .arg(root)
        .assert()
        .stdout(predicate::str::contains("no-raw-invisible-character"));
    assert_eq!(fs::read_to_string(root.join("lib.rs")).unwrap(), rs);
    assert_eq!(fs::read_to_string(root.join("a.ts")).unwrap(), ts);
}

#[test]
fn fix_still_runs_oxlint_fixers_issue_8610() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    fs::write(
        root.join("a.ts"),
        "export function f() { debugger; return 1; }\n",
    )
    .unwrap();

    common::comply()
        .arg("--fix")
        .arg(root)
        .assert()
        .stderr(predicate::str::contains("comply: ran 1 fixer(s)"));
    let ts = fs::read_to_string(root.join("a.ts")).unwrap();
    assert!(!ts.contains("debugger"), "{ts}");
}

#[test]
fn fix_leaves_file_whose_fix_breaks_parse_issue_8610() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    fs::write(
        root.join("comply.toml"),
        "[rules.copy-apostrophe-style]\ndisabled = false\nstyle = \"straight\"\n",
    )
    .unwrap();
    let tsx = "export const P = () => <i title='l’agent' />;\n";
    fs::write(root.join("Page.tsx"), tsx).unwrap();

    common::comply()
        .arg("--fix")
        .arg(root)
        .assert()
        .stderr(predicate::str::contains("Page.tsx"))
        .stdout(predicate::str::contains("copy-apostrophe-style"));
    assert_eq!(fs::read_to_string(root.join("Page.tsx")).unwrap(), tsx);
}

#[test]
fn ansi_fixture_does_not_cost_its_batch_its_diagnostics_issue_8402() {
    // oxlint's json writer echoes source text into `message` unescaped, so a
    // golden fixture storing terminal output verbatim (first byte ESC) yields
    // JSON that serde_json rejects. Every `.ts` file goes into one batch of up
    // to 500, so the sibling's oxlint diagnostic is what proves the batch — and
    // with it the run — survived. "Completes" alone would pass on zero output.
    let dir = TempDir::new().unwrap();
    fs::write(dir.path().join("package.json"), "{\"name\":\"t\"}\n").unwrap();
    fs::write(
        dir.path().join("ansi.ts"),
        "\u{1b}[3;38;2;248;248;242mconst x = 1;\u{1b}[0m\n",
    )
    .unwrap();
    fs::write(
        dir.path().join("other.ts"),
        "export function f() { debugger; }\n",
    )
    .unwrap();

    common::comply()
        .arg(dir.path())
        .assert()
        .stdout(predicate::str::contains("no-debugger"))
        .stderr(predicate::str::contains("crashed unexpectedly").not());
}

/// One long exported function and one standalone comment.
/// Copied verbatim, it trips all three cross-file duplicate rules.
fn duplicated_module_8611() -> String {
    let body: String = (0..25)
        .map(|i| format!("  const value_{i} = computeExpensive(seed, \"param_{i}\");\n"))
        .collect();
    format!(
        "export function computeEverything(seed: number): number {{\n{body}  return value_0 + value_24;\n}}\n\n\
         // Retry budget reasoning: the upstream billing gateway throttles bursts above forty \
         requests, so invoices travel in windows of eight with a pause between them.\n"
    )
}

/// A git repository with `a.ts` committed, ready for staged changes.
fn repo_with_committed_original_8611() -> TempDir {
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    git(root, &["init", "-q"]);
    git(root, &["config", "user.email", "t@example.com"]);
    git(root, &["config", "user.name", "t"]);
    fs::write(root.join("a.ts"), duplicated_module_8611()).unwrap();
    git(root, &["add", "-A"]);
    git(root, &["commit", "-qm", "init"]);
    dir
}

#[test]
fn staged_copy_of_an_unchanged_function_is_reported_issue_8611() {
    let dir = repo_with_committed_original_8611();
    let root = dir.path();
    fs::write(root.join("b.ts"), duplicated_module_8611()).unwrap();
    git(root, &["add", "b.ts"]);

    let on_b_naming_a = |rule: &str| {
        predicate::str::is_match(format!(r"b\.ts:\d+:\d+: error \[{rule}\][^\n]*a\.ts")).unwrap()
    };
    common::comply()
        .current_dir(root)
        .args(["--staged", "--diff-only"])
        .assert()
        .failure()
        .stdout(on_b_naming_a("no-duplicate-function"))
        .stdout(on_b_naming_a("no-clones"))
        .stdout(on_b_naming_a("no-duplicate-comments"));
}

#[test]
fn unchanged_duplicates_stay_out_of_a_staged_scan_issue_8611() {
    let dir = repo_with_committed_original_8611();
    let root = dir.path();
    fs::write(root.join("b.ts"), duplicated_module_8611()).unwrap();
    git(root, &["add", "b.ts"]);
    git(root, &["commit", "-qm", "copy"]);
    fs::write(root.join("c.ts"), "export const unrelated = 1;\n").unwrap();
    git(root, &["add", "c.ts"]);

    common::comply()
        .current_dir(root)
        .arg("--staged")
        .assert()
        .stdout(predicate::str::contains("no-duplicate-function").not())
        .stdout(predicate::str::contains("no-clones").not())
        .stdout(predicate::str::contains("no-duplicate-comments").not());
}

#[test]
fn two_staged_copies_are_reported_once_on_the_last_path_issue_8611() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    git(root, &["init", "-q"]);
    fs::write(root.join("a.ts"), duplicated_module_8611()).unwrap();
    fs::write(root.join("b.ts"), duplicated_module_8611()).unwrap();
    git(root, &["add", "a.ts", "b.ts"]);

    let out = common::comply()
        .current_dir(root)
        .args(["--staged", "--diff-only", "--json"])
        .output()
        .unwrap();
    let stdout = String::from_utf8(out.stdout).unwrap();
    let findings: Vec<serde_json::Value> = serde_json::from_str(&stdout).unwrap();
    let on = |rule: &str| -> Vec<String> {
        findings
            .iter()
            .filter(|f| f["ruleId"] == rule)
            .map(|f| f["path"].as_str().unwrap().to_string())
            .collect()
    };
    for rule in ["no-duplicate-function", "no-clones"] {
        let files = on(rule);
        assert_eq!(files.len(), 1, "{rule}: {stdout}");
        assert!(files[0].ends_with("b.ts"), "{rule}: {stdout}");
    }
}

/// `path:line` of each `rule` finding in a staged `--diff-only` run.
fn staged_findings(root: &std::path::Path, rule: &str) -> Vec<String> {
    findings_with(root, rule, &["--staged", "--diff-only", "--json"])
}

/// `path:line` of each `rule` finding, run with `args`.
fn findings_with(root: &std::path::Path, rule: &str, args: &[&str]) -> Vec<String> {
    let out = common::comply()
        .current_dir(root)
        .args(args)
        .output()
        .unwrap();
    let stdout = String::from_utf8(out.stdout).unwrap();
    let findings: Vec<serde_json::Value> =
        serde_json::from_str(&stdout).unwrap_or_else(|e| panic!("{e}: {stdout}"));
    findings
        .iter()
        .filter(|f| f["ruleId"] == rule)
        .map(|f| format!("{}:{}", f["path"].as_str().unwrap_or_default(), f["line"]))
        .collect()
}

/// Commits `b.ts` as `before`, then stages it as `after`.
fn stage_b_over(before: &str, after: &str) -> TempDir {
    let dir = repo_with_committed_original_8611();
    let root = dir.path();
    fs::write(root.join("b.ts"), before).unwrap();
    git(root, &["add", "b.ts"]);
    git(root, &["commit", "-qm", "b"]);
    fs::write(root.join("b.ts"), after).unwrap();
    git(root, &["add", "b.ts"]);
    dir
}

#[test]
fn diff_only_drops_an_old_copy_touched_inside() {
    let copy = duplicated_module_8611();
    let reindented = copy.replacen("  const value_3 ", "    const value_3 ", 1);
    let dir = stage_b_over(&copy, &reindented);
    assert_eq!(
        staged_findings(dir.path(), "no-duplicate-function"),
        [""; 0]
    );
}

#[test]
fn diff_only_keeps_a_copy_made_inside_an_old_function() {
    let copy = duplicated_module_8611();
    let different = copy.replacen("value_0 + value_24", "value_0 - value_24", 1);
    let dir = stage_b_over(&different, &copy);
    assert_eq!(
        staged_findings(dir.path(), "no-duplicate-function").len(),
        1
    );
}

#[test]
fn diff_only_follows_a_renamed_copy_to_its_base() {
    let copy = duplicated_module_8611();
    let dir = stage_b_over(&copy, &copy);
    let root = dir.path();
    git(root, &["mv", "b.ts", "c.ts"]);
    let reindented = copy.replacen("  const value_3 ", "    const value_3 ", 1);
    fs::write(root.join("c.ts"), reindented).unwrap();
    git(root, &["add", "c.ts"]);
    assert_eq!(staged_findings(root, "no-duplicate-function"), [""; 0]);
}

/// Commits each file's first text, then stages its second.
fn stage_edits<T: AsRef<str>>(files: &[(&str, T, T)]) -> TempDir {
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    git(root, &["init", "-q"]);
    git(root, &["config", "user.email", "t@example.com"]);
    git(root, &["config", "user.name", "t"]);
    for (name, before, _) in files {
        let path = root.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, before.as_ref()).unwrap();
    }
    git(root, &["add", "-A"]);
    git(root, &["commit", "-qm", "init"]);
    for (name, _, after) in files {
        fs::write(root.join(name), after.as_ref()).unwrap();
    }
    git(root, &["add", "-A"]);
    dir
}

/// Edits one line inside the 8611 function.
fn edit_param_12(text: &str) -> String {
    text.replacen("\"param_12\"", "\"param_twelve\"", 1)
}

/// The three cross-file copy rules.
const COPY_RULES: [&str; 3] = [
    "no-clones",
    "no-duplicate-function",
    "no-duplicate-comments",
];

/// Its own function, the 8611 function, then a comment.
/// Each `tag` makes its own function differ.
/// So no-clones sees a single copy.
fn module_with_copies(tag: &str) -> String {
    let own: String = (1..9)
        .map(|i| format!("  const {tag}_{i} = build_{tag}({i}, \"{tag}_{i}\");\n"))
        .collect();
    let module = duplicated_module_8611();
    let (function, _) = module.split_once("\n\n").unwrap();
    let note = retry_note("with a pause between them.");
    format!(
        "export function run_{tag}(): number {{\n{own}  return {tag}_1;\n}}\n\n{function}\n\n{note}"
    )
}

/// Edits one line of the function copy.
/// Edits the second line of the comment copy.
fn edit_both_copies(text: &str) -> String {
    edit_param_12(text).replacen("// requests,", "// calls,", 1)
}

/// Three modules edited alike.
/// Their copies sit at other lines, laid out otherwise.
/// Shape of the no-clones findings at comply 254d80469.
fn three_copies_edited_alike() -> TempDir {
    let function = "\n\nexport function computeEverything";
    let a = module_with_copies("a");
    let b = module_with_copies("b").replacen(
        function,
        "\n\nexport const b = 1;\nexport function computeEverything",
        1,
    );
    let c = module_with_copies("c")
        .replacen(
            function,
            "\n\nexport const c = 2; export function computeEverything",
            1,
        )
        .replacen(
            " = computeExpensive(seed, \"param_3\")",
            "\n    = computeExpensive(seed, \"param_3\")",
            1,
        );
    let edited = [&a, &b, &c].map(|text| edit_both_copies(text));
    stage_edits(&[
        ("a.ts", &a, &edited[0]),
        ("b.ts", &b, &edited[1]),
        ("c.ts", &c, &edited[2]),
    ])
}

/// A full scan reports the copies in b and c.
/// `--diff-only` drops them.
fn assert_copies_edited_alike_are_dropped(rule: &str) {
    let dir = three_copies_edited_alike();
    let all = findings_with(dir.path(), rule, &["--staged", "--json"]);
    assert_eq!(all.len(), 2, "{rule} must see both copies: {all:?}");
    assert_eq!(staged_findings(dir.path(), rule), [""; 0], "{rule}");
}

#[test]
fn diff_only_drops_clones_edited_alike() {
    assert_copies_edited_alike_are_dropped("no-clones");
}

#[test]
fn diff_only_drops_function_copies_edited_alike() {
    assert_copies_edited_alike_are_dropped("no-duplicate-function");
}

#[test]
fn diff_only_drops_comment_copies_edited_alike() {
    assert_copies_edited_alike_are_dropped("no-duplicate-comments");
}

/// Two copies from their first line, edited alike.
/// webstudio 1fd71f550 has this shape, but its copy grew.
#[test]
fn diff_only_drops_two_copies_edited_alike_from_their_first_line() {
    let copy = duplicated_module_8611();
    let edited = edit_param_12(&copy);
    let dir = stage_edits(&[("a.ts", &copy, &edited), ("b.ts", &copy, &edited)]);
    let all = findings_with(dir.path(), "no-clones", &["--staged", "--json"]);
    assert_eq!(all.len(), 1, "no-clones must see the copy: {all:?}");
    assert_eq!(staged_findings(dir.path(), "no-clones"), [""; 0]);
}

/// Two copies edited alike, each with its own comment inside.
/// no-clones skips comments, so the base copy was as long.
#[test]
fn diff_only_drops_clones_edited_alike_around_a_differing_comment() {
    let noted = |note: &str| {
        let comment = format!("  // {note}\n  const value_20");
        duplicated_module_8611().replacen("  const value_20", &comment, 1)
    };
    let (a, b) = (noted("first copy"), noted("second copy"));
    let dir = stage_edits(&[
        ("a.ts", a.clone(), edit_param_12(&a)),
        ("b.ts", b.clone(), edit_param_12(&b)),
    ]);
    let all = findings_with(dir.path(), "no-clones", &["--staged", "--json"]);
    assert_eq!(all.len(), 1, "no-clones must see the copy: {all:?}");
    assert_eq!(staged_findings(dir.path(), "no-clones"), [""; 0]);
}

/// One side edited until it repeats the other.
/// Each rule reports this new copy.
#[test]
fn diff_only_keeps_a_copy_made_by_editing_one_side() {
    let (a, b) = (module_with_copies("a"), module_with_copies("b"));
    let dir = stage_edits(&[("a.ts", &a, &a), ("b.ts", &edit_both_copies(&b), &b)]);
    for rule in COPY_RULES {
        assert_eq!(staged_findings(dir.path(), rule).len(), 1, "{rule}");
    }
}

/// A comment copy inserted above its old twin.
/// The change edits the twin too.
/// The twin then points to the copy's new line.
#[test]
fn diff_only_keeps_a_comment_copy_inserted_above_its_old_twin() {
    let edited = retry_note("with a break between them.");
    let copy = edited
        .replacen("forty\n// requests", "forty requests", 1)
        .replacen("export const windowSize = 8;", "console.log(1);", 1);
    let other = "export const other = 1;\n";
    let dir = stage_edits(&[
        (
            "a.ts",
            retry_note("with a pause between them."),
            format!("{copy}{edited}"),
        ),
        ("z.ts", other.to_owned(), other.to_owned()),
    ]);
    assert_eq!(
        staged_findings(dir.path(), "no-duplicate-comments"),
        ["a.ts:3"]
    );
}

/// Copies edited alike that gain one copied line.
/// The copy grew, as at webstudio 1fd71f550.
#[test]
fn diff_only_keeps_copies_that_grew_alike() {
    let module = duplicated_module_8611();
    let (function, _) = module.split_once("\n\n").unwrap();
    let copy = format!("{function}\n");
    let grown = copy.replacen(
        "  return",
        "  const extra = computeExpensive(seed, \"extra\");\n  return",
        1,
    );
    let dir = stage_edits(&[("a.ts", &copy, &grown), ("b.ts", &copy, &grown)]);
    assert_eq!(staged_findings(dir.path(), "no-clones").len(), 1);
}

/// A two-line comment; `tail` ends its second line.
fn retry_note(tail: &str) -> String {
    format!(
        "// Retry budget reasoning: the upstream billing gateway throttles bursts above forty\n\
         // requests, so invoices travel in windows of eight {tail}\n\
         export const windowSize = 8;\n"
    )
}

#[test]
fn diff_only_drops_an_old_comment_copy_touched_on_its_tail() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    git(root, &["init", "-q"]);
    git(root, &["config", "user.email", "t@example.com"]);
    git(root, &["config", "user.name", "t"]);
    let note = retry_note("with a pause between them.");
    fs::write(root.join("a.ts"), &note).unwrap();
    fs::write(root.join("b.ts"), &note).unwrap();
    git(root, &["add", "-A"]);
    git(root, &["commit", "-qm", "init"]);
    fs::write(
        root.join("b.ts"),
        retry_note("with a long pause between them."),
    )
    .unwrap();
    git(root, &["add", "b.ts"]);
    assert_eq!(staged_findings(root, "no-duplicate-comments"), [""; 0]);
}

/// Two exits in the inner loop of a nested pair.
const INNER_LOOP_EXITS: &str = "\
pub fn sum_small(rows: &[Vec<u32>]) -> u32 {
    let mut total = 0;
    for row in rows {
        for first in row.first() {
            if *first == 0 {
                continue;
            }
            if *first > 9 {
                break;
            }
            total += first;
        }
    }
    total
}
";

/// The inner loop folded into `if let` chains.
/// Its two exits move to the outer loop.
const FOLDED_LOOP_EXITS: &str = "\
pub fn sum_small(rows: &[Vec<u32>]) -> u32 {
    let mut total = 0;
    for row in rows {
        if let Some(first) = row.first() && *first == 0 {
            continue;
        }
        if let Some(first) = row.first() && *first > 9 {
            break;
        }
        total += row.first().copied().unwrap_or(0);
    }
    total
}
";

/// `path:line` of a full staged scan, then of `--diff-only`.
fn full_and_diff_only(dir: &TempDir, rule: &str) -> (Vec<String>, Vec<String>) {
    let all = findings_with(dir.path(), rule, &["--staged", "--json"]);
    (all, staged_findings(dir.path(), rule))
}

/// The finding moves to the outer loop, an unchanged line.
/// Its measure stays the same.
/// Shape of comply 254d80469, on a Measure rule.
#[test]
fn diff_only_drops_a_loop_finding_whose_anchor_moved_in_its_function() {
    let dir = stage_edits(&[("src/lib.rs", INNER_LOOP_EXITS, FOLDED_LOOP_EXITS)]);
    let (all, diff_only) = full_and_diff_only(&dir, "too-many-break-or-continue");
    assert_eq!(all, ["src/lib.rs:3"]);
    assert_eq!(diff_only, [""; 0]);
}

/// The moved finding gains one exit: it grew.
#[test]
fn diff_only_keeps_a_loop_finding_whose_anchor_moved_and_grew() {
    let grown = FOLDED_LOOP_EXITS.replacen(
        "        total += row",
        "        if row.is_empty() {\n            continue;\n        }\n        total += row",
        1,
    );
    let dir = stage_edits(&[("src/lib.rs", INNER_LOOP_EXITS, grown.as_str())]);
    let (all, diff_only) = full_and_diff_only(&dir, "too-many-break-or-continue");
    assert_eq!(all, ["src/lib.rs:3"]);
    assert_eq!(diff_only, ["src/lib.rs:3"]);
}

/// A second loop reaches the measure of an old one.
/// Both sit in one function.
/// Two findings in one element pair with none.
/// So the new one is reported.
#[test]
fn diff_only_keeps_a_loop_that_grew_beside_an_old_one() {
    let base = "\
pub fn tally(rows: &[u32], cols: &[u32]) -> u32 {
    let mut total = 0;
    for row in rows {
        if *row == 0 {
            continue;
        }
        if *row > 9 {
            break;
        }
        total += row;
    }
    for col in cols {
        if *col == 0 {
            continue;
        }
        total += col;
    }
    total
}
";
    let head = base.replacen(
        "        total += col;",
        "        if *col > 9 {\n            break;\n        }\n        total += col;",
        1,
    );
    let dir = stage_edits(&[("src/lib.rs", base, head.as_str())]);
    let (all, diff_only) = full_and_diff_only(&dir, "too-many-break-or-continue");
    assert_eq!(all, ["src/lib.rs:3", "src/lib.rs:12"]);
    assert_eq!(diff_only, ["src/lib.rs:12"]);
}

/// Counter-example at comply 254d80469: a condition folded into `if let`.
/// The Presence finding moves and is reported again.
/// Element pairing would hide findings swapped in one function.
#[test]
fn diff_only_reports_a_presence_finding_whose_anchor_moved() {
    let base = "\
pub fn declared(found: Option<&[&str]>, root: &str, types: &str) -> bool {
    if let Some(deps) =
        found
    {
        if deps.contains(&root)
            || deps.contains(&types)
            || deps.is_empty()
        {
            return true;
        }
    }
    false
}
";
    let head = "\
pub fn declared(found: Option<&[&str]>, root: &str, types: &str) -> bool {
    if let Some(deps) =
        found
        && (deps.contains(&root)
            || deps.contains(&types)
            || deps.is_empty())
    {
        return true;
    }
    false
}
";
    let dir = stage_edits(&[("src/lib.rs", base, head)]);
    assert_eq!(
        staged_findings(dir.path(), "intermediate-variables"),
        ["src/lib.rs:2"]
    );
}

/// A one-crate workspace holding `files` (path, content).
fn rust_crate(files: &[(&str, &str)]) -> TempDir {
    let dir = TempDir::new().unwrap();
    fs::write(
        dir.path().join("Cargo.toml"),
        "[package]\nname = \"fixture\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[workspace]\n",
    )
    .unwrap();
    for (path, content) in files {
        let path = dir.path().join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }
    dir
}

const LEN_ZERO_IN_TEST: &str =
    "#[test]\nfn empty() {\n    let v: Vec<u8> = Vec::new();\n    assert!(v.len() == 0);\n}\n";

#[test]
fn disallowed_method_from_comply_toml_is_reported_issue_8614() {
    let dir = rust_crate(&[
        (
            "comply.toml",
            "[clippy]\ndisallowed-methods = [{ path = \"std::env::var\", reason = \"read Config\" }]\n",
        ),
        (
            "src/lib.rs",
            "pub fn home() -> Option<String> {\n    std::env::var(\"HOME\").ok()\n}\n",
        ),
    ]);

    common::comply()
        .current_dir(dir.path())
        .arg(".")
        .assert()
        .stdout(predicate::str::contains("clippy::disallowed_methods"))
        .stdout(predicate::str::contains("read Config"));
}

#[test]
fn project_clippy_toml_stops_comply_before_clippy_issue_8614() {
    let dir = rust_crate(&[
        (
            "clippy.toml",
            "disallowed-methods = [{ path = \"std::env::var\", reason = \"read Config\" }]\n",
        ),
        (
            "src/lib.rs",
            "pub fn is_none(v: &[u8]) -> bool {\n    v.len() == 0\n}\n",
        ),
    ]);

    common::comply()
        .current_dir(dir.path())
        .arg(".")
        .assert()
        .code(2)
        .stderr(predicate::str::contains("clippy.toml"))
        .stderr(predicate::str::contains("disallowed-methods"))
        .stderr(predicate::str::contains("crashed unexpectedly").not())
        .stdout(predicate::str::contains("clippy::").not());
}

#[test]
fn clippy_reports_test_module_and_tests_dir_once_issue_8614() {
    let lib = format!(
        "pub fn one() -> u8 {{\n    1\n}}\n\n#[cfg(test)]\nmod tests {{\n{LEN_ZERO_IN_TEST}}}\n"
    );
    let dir = rust_crate(&[("src/lib.rs", &lib), ("tests/it.rs", LEN_ZERO_IN_TEST)]);

    let output = common::comply()
        .current_dir(dir.path())
        .arg(".")
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let findings: Vec<&str> = stdout
        .lines()
        .filter(|l| l.contains("clippy::len_zero"))
        .collect();
    assert_eq!(
        findings.iter().filter(|l| l.contains("lib.rs")).count(),
        1,
        "{stdout}"
    );
    assert_eq!(
        findings.iter().filter(|l| l.contains("it.rs")).count(),
        1,
        "{stdout}"
    );
}

#[test]
fn fix_rewrites_clippy_findings_in_tests_dir_issue_8614() {
    let dir = rust_crate(&[
        ("src/lib.rs", "pub fn one() -> u8 {\n    1\n}\n"),
        ("tests/it.rs", LEN_ZERO_IN_TEST),
    ]);

    // `cargo clippy --fix` refuses a package outside any VCS.
    git(dir.path(), &["init", "-q"]);

    common::comply()
        .current_dir(dir.path())
        .args(["--fix", "."])
        .assert()
        .stderr(predicate::str::contains("clippy --fix failed").not());

    let fixed = fs::read_to_string(dir.path().join("tests/it.rs")).unwrap();
    assert!(fixed.contains("is_empty()"), "{fixed}");
}

#[test]
fn fix_reads_the_clippy_table_of_comply_toml_issue_8614() {
    // `manual_range_contains` needs Rust 1.35, so msrv 1.30 keeps the range.
    let dir = rust_crate(&[
        ("comply.toml", "[clippy]\nmsrv = \"1.30\"\n"),
        (
            "src/lib.rs",
            "pub fn small(x: u32) -> bool {\n    x >= 1 && x < 10\n}\n\n\
             pub fn none(v: &[u8]) -> bool {\n    v.len() == 0\n}\n",
        ),
    ]);
    git(dir.path(), &["init", "-q"]);

    common::comply()
        .current_dir(dir.path())
        .args(["--fix", "."])
        .assert()
        .stderr(predicate::str::contains("clippy --fix failed").not());

    let fixed = fs::read_to_string(dir.path().join("src/lib.rs")).unwrap();
    assert!(fixed.contains("is_empty()"), "{fixed}");
    assert!(fixed.contains("x >= 1 && x < 10"), "{fixed}");
}

#[test]
fn discarded_silent_catch_yields_one_diagnostic_issue_8679() {
    // rbaumier/comply#8679: one silent handler, exactly one report.
    let source = "declare const p: Promise<number>;\np.catch(() => undefined);\n";
    let (_dir, path) = write_ts_file("silent.ts", source);
    common::comply()
        .arg(&path)
        .assert()
        .stdout(predicate::str::contains("no-empty-catch"))
        .stderr(predicate::str::contains("comply: 1 violation found"));
}
