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
    let findings = json_findings(&out, "--staged --diff-only");
    let on = |rule: &str| -> Vec<String> {
        findings
            .iter()
            .filter(|f| f["ruleId"] == rule)
            .map(|f| f["path"].as_str().unwrap().to_string())
            .collect()
    };
    for rule in ["no-duplicate-function", "no-clones"] {
        let files = on(rule);
        assert_eq!(files.len(), 1, "{rule}: {findings:#?}");
        assert!(files[0].ends_with("b.ts"), "{rule}: {findings:#?}");
    }
}

/// A repo whose files sit in dirs that predicates name.
/// Each rule of [`ROOT_DIR_RULES`] reads one of them.
const ROOT_DIR_FILES: &[(&str, &str)] = &[
    (
        "package.json",
        r#"{"name":"t","private":true,"dependencies":{"next":"14.2.0","express":"4.21.0","react":"18.3.1","tailwindcss":"3.4.0","i18next":"23.0.0","better-result":"1.0.0","drizzle-orm":"0.33.0","pg":"8.12.0"},"devDependencies":{"@playwright/test":"1.48.0","drizzle-kit":"0.24.0"}}"#,
    ),
    (
        "components/ui/button.jsx",
        "export function Button() {\n  return <button className=\"px-4\">ok</button>;\n}\n",
    ),
    (
        "locales/common.json",
        "{\"home\":{\"title\":\"x\"},\"empty\":\"\"}\n",
    ),
    (
        "lib/find.ts",
        "import { Result } from \"better-result\";\n\
             export async function findUser(id: string): Promise<string | null> {\n  \
             await Result.ok(id);\n  return null;\n}\n",
    ),
    (
        "migrations/001.ts",
        "import { defineConfig } from \"drizzle-kit\";\nexport default defineConfig({});\n",
    ),
    (
        "api/db.ts",
        "import { Pool } from \"pg\";\nexport const pool = new Pool({ max: 10 });\n",
    ),
    (
        "examples/demo.ts",
        "export function f() {\n  return foo(86400);\n}\n",
    ),
    (
        "app/page.jsx",
        "console.log(\"boot\");\nexport default function Page() {\n  return <div>page</div>;\n}\n",
    ),
    (
        "routes/users.js",
        "console.log(\"routes\");\nexport function list() {\n  return [];\n}\n",
    ),
    (
        "src/pages/Home.jsx",
        "export default function Home() {\n  return <div>home</div>;\n}\n",
    ),
    (
        "test/route.jsx",
        "import React from \"react\";\nimport Home from \"../src/pages/Home.jsx\";\n\
             export function App() {\n  return <Home />;\n}\n",
    ),
    (
        "fixtures/clump.js",
        "export function sum(alpha, beta, gamma) { return alpha + beta + gamma; }\n\
             export function product(alpha, beta, gamma) { return alpha * beta * gamma; }\n",
    ),
    (
        "__mocks__/re.js",
        "export function build(x) {\n  return new RegExp(x);\n}\n",
    ),
    (
        "e2e/fixtures.js",
        "export { test } from \"@playwright/test\";\n",
    ),
    (
        "e2e/login.spec.js",
        "import { test } from \"./fixtures.js\";\n\
             test(\"login\", async ({ page }) => {\n  await page.waitForTimeout(1000);\n});\n",
    ),
    ("lib/limits.ts", "export const maxUsers = 10;\n"),
    ("deploy/app.conf", "add_header X-Frame-Options DENY;\n"),
    ("nginx/site.conf", "add_header X-Frame-Options DENY;\n"),
];

const ROOT_DIR_RULES: &[&str] = &[
    "no-side-effects-in-initialization",
    "perf-route-level-code-split",
    "data-clumps",
    "no-new-regex-with-variable",
    "playwright-no-wait-for-timeout",
    "tailwind-require-focus-ring",
    "dead-export",
    "i18n-json-no-nesting",
    "i18n-json-no-empty-values",
    "better-result-no-nullable-return",
    "drizzle-no-drizzle-kit-in-runtime",
    "drizzle-serverless-pool-max-one",
    "no-magic-numbers",
    "unused-file",
    "screaming-snake-for-constants",
    "nginx-add-header-always",
];

/// The `--json` findings of a finished `comply <scope>` run.
/// A failed run panics with its stderr.
fn json_findings(out: &std::process::Output, scope: &str) -> Vec<serde_json::Value> {
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        matches!(out.status.code(), Some(0 | 1)),
        "comply {scope}: {stderr}"
    );
    serde_json::from_slice(&out.stdout)
        .unwrap_or_else(|err| panic!("comply {scope}: {err}: {stderr}"))
}

/// `comply <scope>` findings of [`ROOT_DIR_RULES`], as `path:line rule`.
/// Paths are below the repo, whatever the spelling.
fn root_dir_findings(cwd: &std::path::Path, scope: &str) -> std::collections::BTreeSet<String> {
    let out = common::comply()
        .current_dir(cwd)
        .args([scope, "--json"])
        .output()
        .unwrap();
    json_findings(&out, scope)
        .iter()
        .filter(|f| ROOT_DIR_RULES.contains(&f["ruleId"].as_str().unwrap()))
        .map(|f| {
            let path = f["path"].as_str().unwrap();
            let path = path.rsplit_once("/depot/").map_or(path, |(_, rel)| rel);
            let path = path.strip_prefix("./").unwrap_or(path);
            format!("{path}:{} {}", f["line"], f["ruleId"].as_str().unwrap())
        })
        .collect()
}

/// Write `files` (path, content) below `root`.
fn write_files<'a>(root: &std::path::Path, files: impl IntoIterator<Item = (String, &'a str)>) {
    for (path, content) in files {
        let path = root.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }
}

#[test]
fn full_and_staged_scans_agree_on_root_level_dirs() {
    // Each scan mode spells a path its own way.
    // Neither spelling nor parent dir may change a verdict.
    // `deploy/app.conf` is no nginx config.
    let expected: std::collections::BTreeSet<String> = [
        "api/db.ts:2 drizzle-serverless-pool-max-one",
        "e2e/login.spec.js:3 playwright-no-wait-for-timeout",
        "lib/find.ts:1 unused-file",
        "lib/find.ts:2 dead-export",
        "lib/limits.ts:1 dead-export",
        "lib/limits.ts:1 screaming-snake-for-constants",
        "lib/limits.ts:1 unused-file",
        "locales/common.json:1 i18n-json-no-empty-values",
        "locales/common.json:1 i18n-json-no-nesting",
        "migrations/001.ts:1 unused-file",
        "nginx/site.conf:1 nginx-add-header-always",
    ]
    .map(String::from)
    .into();
    for parent in ["app/test", "fixtures", "generated", "nginx"] {
        let dir = TempDir::new().unwrap();
        let repo = format!("{parent}/depot");
        let root = &dir.path().join(&repo);
        write_files(
            root,
            ROOT_DIR_FILES.iter().map(|(p, c)| (p.to_string(), *c)),
        );
        git(root, &["init", "-q"]);
        git(root, &["add", "-A"]);
        let full = root_dir_findings(root, ".");
        assert_eq!(full, expected, "{parent}: comply .");
        assert_eq!(
            root_dir_findings(root, "--staged"),
            full,
            "{parent}: --staged"
        );
        let relative = root_dir_findings(dir.path(), &repo);
        assert_eq!(relative, full, "{parent}: comply {repo}");
        let absolute = root_dir_findings(dir.path(), root.to_str().unwrap());
        assert_eq!(absolute, full, "{parent}: comply <absolute path>");
    }
}

/// Packages nested in the repo of [`ROOT_DIR_FILES`].
const NESTED_PACKAGE_FILES: &[(&str, &str)] = &[
    (
        "test/fixtures/proj/package.json",
        "{\"name\":\"proj\",\"private\":true,\"dependencies\":{\"i18next\":\"23.0.0\"}}\n",
    ),
    (
        "test/fixtures/proj/src/limits.ts",
        "export const maxUsers = 10;\n",
    ),
    (
        "test/fixtures/proj/src/clump.js",
        "export function sum(alpha, beta, gamma) { return alpha + beta + gamma; }\n\
         export function product(alpha, beta, gamma) { return alpha * beta * gamma; }\n",
    ),
    (
        "test/fixtures/proj/locales/en.json",
        "{\"home\":{\"title\":\"x\"},\"empty\":\"\"}\n",
    ),
    ("e2e/package.json", "{\"name\":\"e2e\",\"private\":true}\n"),
    (
        "docs/package.json",
        "{\"name\":\"docs\",\"private\":true}\n",
    ),
    ("docs/limits.ts", "export const maxUsers = 10;\n"),
];

#[test]
fn staged_scans_read_dirs_below_the_repo_in_nested_packages() {
    // A nested package.json roots the project, never the dir names.
    // `--staged` took its root from the first staged file.
    // First `docs/`, the early dirs moved under `src/`, then `__mocks__/re.js`.
    let early = ["__mocks__/", "api/", "app/", "components/", "deploy/"];
    for docs_first in [true, false] {
        let dir = TempDir::new().unwrap();
        let root = &dir.path().join("depot");
        let files = ROOT_DIR_FILES
            .iter()
            .chain(NESTED_PACKAGE_FILES)
            .map(|(path, content)| {
                let moved = docs_first && early.iter().any(|dir| path.starts_with(dir));
                let path = if moved {
                    format!("src/{path}")
                } else {
                    path.to_string()
                };
                (path, *content)
            });
        write_files(root, files);
        git(root, &["init", "-q"]);
        git(root, &["add", "-A"]);
        let full = root_dir_findings(root, ".");
        for nested in ["test/fixtures/proj/", "e2e/", "docs/"] {
            assert!(
                full.iter().any(|f| f.starts_with(nested)),
                "{nested}: {full:#?}"
            );
        }
        assert_eq!(
            root_dir_findings(root, "--staged"),
            full,
            "docs first: {docs_first}"
        );

        // Staged alone, the fixture project roots the project.
        git(root, &["rm", "-r", "-q", "--cached", "."]);
        git(root, &["add", "test/fixtures/proj"]);
        let in_proj = full
            .iter()
            .filter(|f| f.starts_with("test/fixtures/proj/"))
            .cloned()
            .collect();
        assert_eq!(
            root_dir_findings(root, "--staged"),
            in_proj,
            "docs first: {docs_first}"
        );
    }
}

/// `comply <scope>` findings in `cwd`, as `path:line rule`.
/// Paths are below `repo`, whatever the spelling.
fn findings_below_repo(
    repo: &std::path::Path,
    cwd: &std::path::Path,
    scope: &str,
) -> std::collections::BTreeSet<String> {
    let out = common::comply()
        .current_dir(cwd)
        .args([scope, "--json"])
        .output()
        .unwrap();
    let repo = fs::canonicalize(repo).unwrap();
    json_findings(&out, scope)
        .iter()
        .map(|f| {
            let path = fs::canonicalize(cwd.join(f["path"].as_str().unwrap())).unwrap();
            let path = path.strip_prefix(&repo).unwrap().display().to_string();
            format!("{path}:{} {}", f["line"], f["ruleId"].as_str().unwrap())
        })
        .collect()
}

#[test]
fn dir_verdicts_ignore_a_stray_package_json_above_the_repo() {
    // The repo sits below a `test/` dir and a package.json.
    // It holds its own `test/` dir.
    // Dir-name verdicts read only the repo's own dirs.
    // `a_stray_package_json_above_the_repo_is_not_its_root` holds the root.
    let dir = TempDir::new().unwrap();
    fs::write(dir.path().join("package.json"), "{}\n").unwrap();
    let repo = &dir.path().join("test/depot");
    write_files(
        repo,
        [
            (
                "Cargo.toml".to_string(),
                "[package]\nname = \"depot\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[workspace]\n",
            ),
            (
                "src/lib.rs".to_string(),
                "pub struct Config {\n    pub port: u16,\n}\n",
            ),
            (
                "test/helpers.rs".to_string(),
                "pub fn pause() {\n    std::thread::sleep(std::time::Duration::from_secs(1));\n}\n",
            ),
        ],
    );
    git(repo, &["init", "-q"]);
    git(repo, &["add", "-A"]);
    let full = findings_below_repo(repo, repo, ".");
    for sentinel in [
        "src/lib.rs:1 rust-impl-debug-on-public-types",
        "test/helpers.rs:2 rust-no-sleep-in-test",
    ] {
        assert!(full.contains(sentinel), "{sentinel}: {full:#?}");
    }
    let absolute = findings_below_repo(repo, repo, repo.to_str().unwrap());
    assert_eq!(absolute, full, "comply <absolute path>");

    // Run in `test/`, which stays a test dir.
    let sub = &repo.join("test");
    let in_sub: std::collections::BTreeSet<String> = full
        .iter()
        .filter(|f| f.starts_with("test/"))
        .cloned()
        .collect();
    assert_eq!(
        findings_below_repo(repo, sub, "."),
        in_sub,
        "cd test && comply ."
    );
    let pwd = findings_below_repo(repo, sub, sub.to_str().unwrap());
    assert_eq!(pwd, in_sub, "cd test && comply $PWD");
}

#[test]
fn a_sibling_scope_never_roots_at_the_working_dir() {
    // `a/` is not above `../b`: it never roots the scan.
    // Rooted at `a/`, `b` leaves its Cargo workspace.
    let dir = TempDir::new().unwrap();
    let repo = dir.path();
    write_files(
        repo,
        [
            (
                "depot/Cargo.toml".to_string(),
                "[workspace]\nmembers = [\"b\"]\n",
            ),
            (
                "depot/a/package.json".to_string(),
                r#"{"name":"a","private":true}"#,
            ),
            (
                "depot/b/Cargo.toml".to_string(),
                "[package]\nname = \"b\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
            ),
        ],
    );
    git(repo, &["init", "-q"]);
    git(repo, &["add", "-A"]);
    let depot = &repo.join("depot");
    assert_eq!(
        findings_below_repo(repo, &depot.join("a"), "../b"),
        findings_below_repo(repo, depot, "b"),
        "cd depot/a && comply ../b"
    );
}

#[test]
fn a_staged_scan_from_an_nginx_dir_reads_its_configs() {
    // From `nginx/`, git lists `site.conf` with no dir.
    // Below the repo, its dir is still `nginx/`.
    let dir = TempDir::new().unwrap();
    let repo = dir.path();
    let config = "add_header X-Frame-Options DENY;\n";
    write_files(repo, [("nginx/site.conf".to_string(), config)]);
    git(repo, &["init", "-q"]);
    git(repo, &["add", "-A"]);
    let nginx = &repo.join("nginx");
    let full = findings_below_repo(repo, nginx, ".");
    let finding = "nginx/site.conf:1 nginx-add-header-always";
    assert!(full.contains(finding), "cd nginx && comply .: {full:#?}");
    assert_eq!(
        findings_below_repo(repo, nginx, "--staged"),
        full,
        "cd nginx && comply --staged"
    );
}

/// Findings of `rule` for `comply <args> --json` run in `cwd`.
fn rule_findings(cwd: &std::path::Path, args: &[&str], rule: &str) -> usize {
    rule_findings_with(cwd, args, rule, &[])
}

/// [`rule_findings`] with the extra environment `envs`.
fn rule_findings_with(
    cwd: &std::path::Path,
    args: &[&str],
    rule: &str,
    envs: &[(&str, &std::path::Path)],
) -> usize {
    let out = common::comply()
        .current_dir(cwd)
        .envs(envs.iter().copied())
        .args(args)
        .arg("--json")
        .output()
        .unwrap();
    json_findings(&out, &args.join(" "))
        .iter()
        .filter(|f| f["ruleId"] == rule)
        .count()
}

const LONE_CRATE: &str = "[package]\nname = \"a\"\nversion = \"0.1.0\"\nedition = \"2021\"\n";

#[test]
fn a_lone_crate_is_reported_in_every_scan_mode() {
    // Its own manifest never makes the crate a workspace member.
    let dir = TempDir::new().unwrap();
    let depot = &dir.path().join("depot");
    write_files(depot, [("Cargo.toml".to_string(), LONE_CRATE)]);
    git(depot, &["init", "-q"]);
    git(depot, &["add", "-A"]);
    let pwd = depot.to_str().unwrap();
    for (cwd, scope) in [
        (depot.as_path(), "."),
        (depot.as_path(), pwd),
        (depot.as_path(), "--staged"),
        (dir.path(), "depot"),
    ] {
        let found = rule_findings(cwd, &[scope], "cargo-release-profile-lto");
        assert_eq!(found, 1, "comply {scope} in {}", cwd.display());
    }
}

#[test]
fn a_manifest_above_the_repo_never_makes_a_crate_a_member() {
    // Each spelling of the crate stops at the repo.
    let dir = TempDir::new().unwrap();
    let stray = "[workspace]\nmembers = [\"r/crates/a\"]\n";
    fs::write(dir.path().join("Cargo.toml"), stray).unwrap();
    let repo = &dir.path().join("r");
    write_files(repo, [("crates/a/Cargo.toml".to_string(), LONE_CRATE)]);
    git(repo, &["init", "-q"]);
    for scope in [
        ".",
        "./crates/a/Cargo.toml",
        "crates/a/Cargo.toml",
        "crates",
    ] {
        let found = rule_findings(repo, &[scope], "cargo-release-profile-lto");
        assert_eq!(found, 1, "comply {scope}");
    }
}

#[test]
fn a_karma_config_above_the_package_is_never_read() {
    // Karma reads `./karma.conf.*` from the cwd only.
    // So the package bounds the walk.
    let dir = TempDir::new().unwrap();
    let repo = &dir.path().join("repo");
    let workspace = r#"{"name":"root","private":true,"workspaces":["packages/*"]}"#;
    let app = r#"{"name":"app","version":"0.0.0","devDependencies":{"vitest":"^3.0.0"}}"#;
    let karma = "module.exports = function (config) { config.set({}); };\n";
    let spec = "import { it } from 'vitest';\nit('waits', (done) => { done(); });\n";
    write_files(
        repo,
        [
            ("package.json".to_string(), workspace),
            ("packages/app/package.json".to_string(), app),
            ("packages/app/src/a.test.ts".to_string(), spec),
        ],
    );
    git(repo, &["init", "-q"]);
    git(repo, &["add", "-A"]);
    let runs: Vec<(&str, &str)> = [".", "packages/app", "packages/app/src"]
        .into_iter()
        .flat_map(|cwd| [(cwd, "."), (cwd, "--staged")])
        .collect();
    let verdicts = || -> Vec<usize> {
        runs.iter()
            .map(|(cwd, scope)| rule_findings(&repo.join(cwd), &[scope], "vitest-no-done-callback"))
            .collect()
    };
    let without = verdicts();
    for karma_dir in [repo.as_path(), dir.path()] {
        let config = karma_dir.join("karma.conf.js");
        fs::write(&config, karma).unwrap();
        git(repo, &["add", "-A"]);
        let at = config.display();
        assert_eq!(verdicts(), without, "{runs:?}, config {at}");
        fs::remove_file(&config).unwrap();
    }
    // Without a config, every cwd reports the spec.
    assert_eq!(without, vec![1; runs.len()], "{runs:?}");
}

#[test]
fn a_foreign_repo_never_roots_an_untracked_project() {
    // The repo above tracks none of the crate's files.
    let dir = TempDir::new().unwrap();
    let outer = dir.path();
    fs::write(outer.join("notes.md"), "x\n").unwrap();
    git(outer, &["init", "-q"]);
    git(outer, &["add", "notes.md"]);
    let app = outer.join("demos/app");
    let lib = "pub struct Config {\n    pub port: u16,\n}\n";
    write_files(
        &app,
        [
            ("Cargo.toml".to_string(), LONE_CRATE),
            ("src/lib.rs".to_string(), lib),
        ],
    );
    let rule = "rust-impl-debug-on-public-types";
    let absolute = app.to_str().unwrap();
    for scope in [".", absolute] {
        assert_eq!(rule_findings(&app, &[scope], rule), 1, "comply {scope}");
    }
    // Once tracked, the repo roots the crate below `demos/`.
    git(outer, &["add", "-A"]);
    for scope in [".", absolute] {
        assert_eq!(rule_findings(&app, &[scope], rule), 0, "comply {scope}");
        let ceiling = [("GIT_CEILING_DIRECTORIES", outer)];
        let found = rule_findings_with(&app, &[scope], rule, &ceiling);
        assert_eq!(found, 1, "comply {scope}, ceiling above the crate");
    }
}

/// Diagnostics `comply lsp` publishes for `files` below `workspace`.
/// Written `path:line rule`, paths below the workspace.
/// `initialize` announces `folders`, or none when empty.
/// Bounded waits: a silent server fails.
fn lsp_findings(
    workspace: &std::path::Path,
    files: &[&str],
    folders: &[&std::path::Path],
) -> std::collections::BTreeSet<String> {
    use std::io::{BufRead, Read, Write};
    let mut child = std::process::Command::new(env!("CARGO_BIN_EXE_comply"))
        .arg("lsp")
        .env("HOME", env!("CARGO_TARGET_TMPDIR"))
        .current_dir(env!("CARGO_TARGET_TMPDIR"))
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = std::io::BufReader::new(child.stdout.take().unwrap());
    let (tx, rx) = std::sync::mpsc::channel::<serde_json::Value>();
    std::thread::spawn(move || {
        loop {
            let mut len = 0;
            let mut line = String::new();
            while stdout.read_line(&mut line).is_ok_and(|n| n > 0) && line != "\r\n" {
                if let Some(n) = line.trim_end().strip_prefix("Content-Length: ") {
                    len = n.parse().unwrap();
                }
                line.clear();
            }
            let mut body = vec![0; len];
            if len == 0 || stdout.read_exact(&mut body).is_err() {
                return;
            }
            if tx.send(serde_json::from_slice(&body).unwrap()).is_err() {
                return;
            }
        }
    });
    let mut send = |message: serde_json::Value| {
        let body = message.to_string();
        write!(stdin, "Content-Length: {}\r\n\r\n{body}", body.len()).unwrap();
        stdin.flush().unwrap();
    };
    let wait = std::time::Duration::from_secs(30);
    let root = format!("file://{}", workspace.display());
    let folders: Vec<serde_json::Value> = folders
        .iter()
        .map(|folder| serde_json::json!({"uri": format!("file://{}", folder.display()), "name": "folder"}))
        .collect();
    let folders = if folders.is_empty() {
        serde_json::Value::Null
    } else {
        serde_json::Value::Array(folders)
    };
    send(serde_json::json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {"capabilities": {}, "workspaceFolders": folders},
    }));
    while rx.recv_timeout(wait).unwrap()["id"] != 1 {}
    send(serde_json::json!({"jsonrpc": "2.0", "method": "initialized", "params": {}}));
    let mut pending = std::collections::BTreeSet::new();
    for file in files {
        let uri = format!("{root}/{file}");
        let text = fs::read_to_string(workspace.join(file)).unwrap();
        let document =
            serde_json::json!({"uri": uri, "languageId": "", "version": 1, "text": text});
        send(serde_json::json!({
            "jsonrpc": "2.0",
            "method": "textDocument/didOpen",
            "params": {"textDocument": document},
        }));
        pending.insert(uri);
    }
    let mut findings = std::collections::BTreeSet::new();
    while !pending.is_empty() {
        let message = rx.recv_timeout(wait).unwrap();
        if message["method"] != "textDocument/publishDiagnostics" {
            continue;
        }
        let uri = message["params"]["uri"].as_str().unwrap();
        assert!(pending.remove(uri), "published twice: {uri}");
        let path = uri.strip_prefix(&format!("{root}/")).unwrap();
        for d in message["params"]["diagnostics"].as_array().unwrap() {
            let line = d["range"]["start"]["line"].as_u64().unwrap();
            let line = line.checked_add(1).unwrap();
            findings.insert(format!("{path}:{line} {}", d["code"].as_str().unwrap()));
        }
    }
    child.kill().unwrap();
    child.wait().unwrap();
    findings
}

/// Rules of [`ROOT_DIR_FILES`] that `comply lsp` runs.
/// In process, file by file. No oxlint, no project index.
const LSP_RULES: &[&str] = &[
    "newline-after-import",
    "sql-require-transaction-timeout",
    "html-require-button-type",
    "react-button-has-type",
    "no-wait-for-timeout",
    "numeric-separators-style",
    "api-branded-id-types",
    "option-vs-result",
    "screaming-snake-for-constants",
    "filename-naming-convention",
    "no-generic-names",
];

fn on_lsp_rules(
    findings: std::collections::BTreeSet<String>,
) -> std::collections::BTreeSet<String> {
    findings
        .into_iter()
        .filter(|f| {
            f.rsplit_once(' ')
                .is_some_and(|(_, rule)| LSP_RULES.contains(&rule))
        })
        .collect()
}

#[test]
fn lsp_reads_dirs_below_the_repo_like_the_cli() {
    // Below `fixtures/`, the editor keeps the repo's dir names.
    // With or without a workspace folder, the repo roots them.
    let files: Vec<&str> = ROOT_DIR_FILES
        .iter()
        .map(|(path, _)| *path)
        .filter(|path| !path.ends_with(".conf"))
        .collect();
    for parent in ["work", "fixtures"] {
        let dir = TempDir::new().unwrap();
        let root = &dir.path().join(parent).join("depot");
        write_files(
            root,
            ROOT_DIR_FILES.iter().map(|(p, c)| (p.to_string(), *c)),
        );
        git(root, &["init", "-q"]);
        let cli = on_lsp_rules(findings_below_repo(root, root, "."));
        assert!(
            cli.contains("lib/limits.ts:1 screaming-snake-for-constants"),
            "{cli:#?}"
        );
        for folders in [vec![root.as_path()], vec![]] {
            let lsp = on_lsp_rules(lsp_findings(root, &files, &folders));
            assert_eq!(lsp, cli, "{parent}/depot, workspace folders: {folders:?}");
        }
    }
}

#[test]
fn lsp_reads_dirs_below_the_repo_in_any_workspace_folder() {
    // A nested package opened alone, then two sibling folders.
    // The repo sits below `test/`: a whole path reads it.
    let dir = TempDir::new().unwrap();
    let root = &dir.path().join("test/depot");
    let files = ROOT_DIR_FILES.iter().chain(NESTED_PACKAGE_FILES);
    write_files(
        root,
        files.map(|(path, content)| (path.to_string(), *content)),
    );
    git(root, &["init", "-q"]);
    git(root, &["add", "-A"]);
    let cli = on_lsp_rules(findings_below_repo(root, root, "."));
    let sentinel = "lib/limits.ts:1 screaming-snake-for-constants";
    assert!(cli.contains(sentinel), "{cli:#?}");
    // The CLI findings of `opened`, written below `prefix`.
    let cli_on = |prefix: &str, opened: &[&str]| -> std::collections::BTreeSet<String> {
        cli.iter()
            .filter_map(|finding| finding.strip_prefix(prefix))
            .filter(|finding| {
                let path = finding.split_once(':').map(|(path, _)| path);
                opened.iter().any(|file| path == Some(*file))
            })
            .map(str::to_string)
            .collect()
    };
    let proj = root.join("test/fixtures/proj");
    let nested = ["src/limits.ts", "src/clump.js"];
    let lsp = on_lsp_rules(lsp_findings(&proj, &nested, &[proj.as_path()]));
    let expected = cli_on("test/fixtures/proj/", &nested);
    assert_eq!(lsp, expected, "workspace folder: test/fixtures/proj");
    let siblings = ["docs/limits.ts", "lib/limits.ts"];
    let (docs, lib) = (root.join("docs"), root.join("lib"));
    let lsp = on_lsp_rules(lsp_findings(root, &siblings, &[&docs, &lib]));
    assert_eq!(lsp, cli_on("", &siblings), "workspace folders: docs, lib");
}

#[test]
fn lsp_reads_the_deps_tree_below_the_repo_like_the_cli() {
    // A project beside the repo declares the dep.
    // The LSP has no project root: the walk bounds it.
    let dir = TempDir::new().unwrap();
    let root = &dir.path().join("depot");
    write_files(
        dir.path(),
        [
            ("package.json", r#"{"name":"outer"}"#),
            (
                "other/package.json",
                r#"{"name":"other","dependencies":{"left-pad":"1.0.0"}}"#,
            ),
            ("depot/package.json", r#"{"name":"app"}"#),
            (
                "depot/src/a.ts",
                "import pad from 'left-pad';\nexport const x = pad;\n",
            ),
        ]
        .map(|(path, content)| (path.to_string(), content)),
    );
    git(root, &["init", "-q"]);
    git(root, &["add", "-A"]);
    let finding = "src/a.ts:1 no-implicit-deps";
    let cli = findings_below_repo(root, root, ".");
    assert!(cli.contains(finding), "{cli:#?}");
    let lsp = lsp_findings(root, &["src/a.ts"], &[root.as_path()]);
    assert!(lsp.contains(finding), "{lsp:#?}");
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
