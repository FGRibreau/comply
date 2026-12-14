//! E2E regression tests — one per round of fixes, locking in the fix.

mod common;

use common::write_ts_file;
use predicates::prelude::*;
use std::fs;
use std::path::{Path, PathBuf};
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
    common::without_type_aware_rules(dir.path());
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
    common::without_type_aware_rules(dir.path());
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
    common::without_type_aware_rules(root);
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
fn diff_only_from_a_subdirectory_keeps_the_staged_findings() {
    // From a subdirectory, `--staged` lists cwd-relative paths.
    // The diff keys stay repo-relative.
    // The gate then answered "all clear".
    // The same index had findings from the root.
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    let sub = root.join("sub");
    fs::create_dir(&sub).unwrap();
    common::without_type_aware_rules(root);
    common::without_type_aware_rules(&sub);
    git(root, &["init", "-q"]);
    git(root, &["config", "user.email", "t@example.com"]);
    git(root, &["config", "user.name", "t"]);

    fs::write(sub.join("a.ts"), "export const one = 1;\n").unwrap();
    git(root, &["add", "-A"]);
    git(root, &["commit", "-qm", "init"]);

    fs::write(
        sub.join("a.ts"),
        "export const one = 1;\nexport const two = a ? b ? 1 : 2 : 3;\n",
    )
    .unwrap();
    git(root, &["add", "-A"]);

    common::comply()
        .current_dir(&sub)
        .args(["--staged", "--diff-only"])
        .assert()
        .stdout(predicate::str::contains("a.ts:2"))
        .stdout(predicate::str::contains("no-nested-ternary"));
}

#[test]
fn working_tree_lints_untracked_files_but_not_ignored_ones() {
    // `--working-tree` listed `git diff` paths only.
    // A new folder passed, then the commit gate refused it.
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    common::without_type_aware_rules(root);
    git(root, &["init", "-q"]);
    git(root, &["config", "user.email", "t@example.com"]);
    git(root, &["config", "user.name", "t"]);
    fs::write(root.join(".gitignore"), "ignored/\n").unwrap();
    fs::write(root.join("a.ts"), "export const one = 1;\n").unwrap();
    git(root, &["add", "-A"]);
    git(root, &["commit", "-qm", "init"]);

    let nested = "export const one = 1;\nexport const two = a ? b ? 1 : 2 : 3;\n";
    fs::create_dir(root.join("fresh")).unwrap();
    fs::write(root.join("fresh/new.ts"), nested).unwrap();
    fs::create_dir(root.join("ignored")).unwrap();
    fs::write(root.join("ignored/skip.ts"), nested).unwrap();

    for args in [&["--working-tree"][..], &["--working-tree", "--diff-only"]] {
        common::comply()
            .current_dir(root)
            .args(args)
            .assert()
            .stdout(predicate::str::contains("new.ts:2"))
            .stdout(predicate::str::contains("no-nested-ternary"))
            .stdout(predicate::str::contains("skip.ts").not());
    }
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
    // An empty `COMPLY_TYPESCRIPT_GO_ROOTS` keeps the gap genuine.
    // The host's own install would otherwise answer the lookup.
    common::comply()
        .env("COMPLY_TYPESCRIPT_GO_ROOTS", "")
        .arg(dir.path())
        .assert()
        .code(2)
        .stderr(predicate::str::contains(
            "comply: type-aware analysis needs",
        ))
        .stderr(predicate::str::contains("no global node_modules was found"))
        .stderr(predicate::str::contains("crashed unexpectedly").not())
        .stderr(predicate::str::contains("github.com/rbaumier/comply/issues").not());
}

/// Write a typescript-go stand-in under `node_modules`.
/// It resolves as `<pkg>/unstable/sync` and `<pkg>/unstable/ast`.
/// Its API refuses to start, on purpose.
/// So a run that reaches it ends on `api-init-failed`.
fn write_typescript_go_stub(node_modules: &std::path::Path, pkg: &str) {
    let dir = node_modules.join(pkg);
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("package.json"),
        format!(
            "{{\"name\":\"{pkg}\",\"version\":\"7.0.0\",\"exports\":{{\
             \"./unstable/sync\":\"./sync.mjs\",\"./unstable/ast\":\"./ast.mjs\"}}}}\n"
        ),
    )
    .unwrap();
    fs::write(
        dir.join("sync.mjs"),
        "export const TypeFlags = {};\n\
         export class API {\n\
         constructor() { throw new Error(\"stub typescript-go\"); }\n\
         }\n",
    )
    .unwrap();
    fs::write(
        dir.join("ast.mjs"),
        "export const SyntaxKind = {};\n\
         export const computeLineStarts = () => [0];\n\
         export const getTokenPosOfNode = () => 0;\n",
    )
    .unwrap();
}

#[test]
fn type_aware_falls_back_to_a_machine_wide_typescript_go() {
    // A repo on TypeScript 5 carries no typescript-go.
    // A per-repo install is not the only kind.
    // Refusing such repos earned each a symlink.
    let dir = TempDir::new().unwrap();
    fs::write(dir.path().join("package.json"), "{\"name\":\"t\"}\n").unwrap();
    fs::write(
        dir.path().join("tsconfig.json"),
        "{\"compilerOptions\":{\"strict\":true},\"include\":[\"src\"]}\n",
    )
    .unwrap();
    fs::create_dir(dir.path().join("src")).unwrap();
    fs::write(dir.path().join("src/index.ts"), "export const one = 1;\n").unwrap();

    // Node resolves from a `node_modules` directory.
    // That is what every route yields.
    let global = TempDir::new().unwrap();
    let node_modules = global.path().join("node_modules");
    write_typescript_go_stub(&node_modules, "@typescript/native-preview");

    common::comply()
        .env("COMPLY_TYPESCRIPT_GO_ROOTS", &node_modules)
        .arg(dir.path())
        .assert()
        .code(2)
        // Reached from outside the project.
        // No longer refused for being absent there.
        .stderr(predicate::str::contains("api-init-failed"))
        .stderr(predicate::str::contains("could not be resolved").not());
}

/// Enables the two opt-in French copy rules.
const COPY_RULES_TOML: &str = "[rules.french-nbsp-before-punctuation]\ndisabled = false\n\
    [rules.copy-apostrophe-style]\ndisabled = false\n";

#[test]
fn fix_rewrites_each_copy_finding_in_its_context_issue_8610() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    common::config_without_type_aware_rules(root, COPY_RULES_TOML);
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
    common::config_without_type_aware_rules(root, COPY_RULES_TOML);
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
    common::config_without_type_aware_rules(root, COPY_RULES_TOML);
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
    common::without_type_aware_rules(root);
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
    common::without_type_aware_rules(root);
    // `no-useless-rename` carries a safe fix, which `oxlint --fix` applies.
    fs::write(
        root.join("a.ts"),
        "export function f(o: { a: number }) { const { a: a } = o; return a; }\n",
    )
    .unwrap();

    common::comply()
        .arg("--fix")
        .arg(root)
        .assert()
        .stderr(predicate::str::contains("comply: ran 1 fixer(s)"));
    let ts = fs::read_to_string(root.join("a.ts")).unwrap();
    assert!(ts.contains("const { a } = o"), "{ts}");
}

#[test]
fn fix_leaves_file_whose_fix_breaks_parse_issue_8610() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    common::config_without_type_aware_rules(
        root,
        "[rules.copy-apostrophe-style]\ndisabled = false\nstyle = \"straight\"\n",
    );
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
    common::without_type_aware_rules(dir.path());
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
    common::without_type_aware_rules(root);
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
    common::without_type_aware_rules(root);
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

/// A one-crate workspace holding `files` (path, content).
/// A `Cargo.toml` among `files` replaces the default manifest.
fn rust_crate(files: &[(&str, &str)]) -> TempDir {
    let manifest = (
        "Cargo.toml",
        "[package]\nname = \"fixture\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[workspace]\n",
    );
    tree(&[&[manifest][..], files].concat())
}

/// A temp dir holding `files` (path, content).
fn tree(files: &[(&str, &str)]) -> TempDir {
    let dir = TempDir::new().unwrap();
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

/// A crate whose integration test needs the `extra` feature.
/// That test compares a length to zero.
fn feature_gated_crate() -> TempDir {
    let dir = rust_crate(&[
        (
            "Cargo.toml",
            "[package]\nname = \"fixture\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n\
             [features]\nextra = []\n\n[workspace]\n",
        ),
        (
            "src/lib.rs",
            "#[cfg(feature = \"extra\")]\npub fn extra() -> Vec<u8> {\n    Vec::new()\n}\n",
        ),
        (
            "tests/it.rs",
            "#[test]\nfn empty() {\n    assert!(fixture::extra().len() == 0);\n}\n",
        ),
    ]);
    git(dir.path(), &["init", "-q"]);
    dir
}

#[test]
fn clippy_lints_a_test_that_requires_a_feature() {
    let dir = feature_gated_crate();

    common::comply()
        .current_dir(dir.path())
        .arg(".")
        .assert()
        .stdout(predicate::str::contains("clippy::len_zero"));
}

#[test]
fn fix_rewrites_a_test_that_requires_a_feature() {
    let dir = feature_gated_crate();

    common::comply()
        .current_dir(dir.path())
        .args(["--fix", "."])
        .assert()
        .stderr(predicate::str::contains("clippy --fix failed").not());

    let fixed = fs::read_to_string(dir.path().join("tests/it.rs")).unwrap();
    assert!(fixed.contains("is_empty()"), "{fixed}");
}

#[test]
fn a_javascript_only_set_is_not_refused_for_a_missing_tsconfig() {
    // JavaScript carries no type annotations.
    // A missing tsconfig.json is then nothing to analyze.
    // Refusing would block every commit on plain `.js`.
    let dir = TempDir::new().unwrap();
    fs::write(
        dir.path().join("app.js"),
        "var total = 1;\nif (total == 2) { console.log(total); }\n",
    )
    .unwrap();

    common::comply()
        .arg(dir.path())
        .assert()
        .code(1)
        .stdout(predicate::str::contains("app.js"))
        .stderr(predicate::str::contains("tsconfig").not());
}

#[test]
fn a_tsconfig_is_looked_up_for_every_typescript_file_not_only_the_first_file() {
    // Scripts in deploy/, TypeScript in frontend/, both staged.
    // The lookup started from the first file only.
    // It refused although frontend/ has a tsconfig.json.
    let dir = TempDir::new().unwrap();
    fs::write(dir.path().join("package.json"), "{\"name\":\"t\"}\n").unwrap();
    fs::create_dir(dir.path().join("deploy")).unwrap();
    fs::write(
        dir.path().join("deploy/render.mjs"),
        "export const page = 1;\n",
    )
    .unwrap();
    fs::create_dir(dir.path().join("frontend")).unwrap();
    fs::write(
        dir.path().join("frontend/tsconfig.json"),
        "{\"compilerOptions\":{\"strict\":true},\"include\":[\"*.ts\"]}\n",
    )
    .unwrap();
    fs::write(dir.path().join("frontend/a.ts"), "export const one = 1;\n").unwrap();

    git(dir.path(), &["init", "-q"]);
    git(dir.path(), &["add", "deploy", "frontend/a.ts"]);

    common::comply()
        .current_dir(dir.path())
        .args(["--staged", "--diff-only"])
        .assert()
        .stderr(predicate::str::contains("no tsconfig.json").not());
}

#[test]
fn type_aware_rules_that_could_not_run_are_an_error_not_all_clear() {
    // The phase needs a tsconfig.json for its program.
    // Without one it skipped every rule on a notice.
    // The run still ended on "all clear", exit 0.
    let dir = TempDir::new().unwrap();
    fs::write(dir.path().join("package.json"), "{\"name\":\"t\"}\n").unwrap();
    fs::write(
        dir.path().join("a.ts"),
        "export function addNumbers(left: number, right: number): number {\n  return left + right;\n}\n",
    )
    .unwrap();

    common::comply()
        .arg(dir.path())
        .assert()
        .code(2)
        .stdout(predicate::str::contains("all clear").not())
        .stderr(predicate::str::contains("tsconfig.json"));
}

#[test]
fn clippy_that_cannot_compile_is_an_error_not_all_clear() {
    // A crate clippy cannot build yields no lint at all: rustc's own errors
    // carry no `clippy::` code, so they were dropped and comply printed
    // "all clear". A sqlx `query!` against an unreachable database is the
    // usual cause. comply must fail and say why, never report a clean run.
    let dir = TempDir::new().unwrap();
    fs::write(
        dir.path().join("Cargo.toml"),
        "[package]\nname = \"broken\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[dependencies]\n",
    )
    .unwrap();
    fs::create_dir(dir.path().join("src")).unwrap();
    fs::write(
        dir.path().join("src/lib.rs"),
        "/// Returns one.\npub fn one() -> u32 {\n    \"one\"\n}\n",
    )
    .unwrap();

    common::comply()
        .arg(dir.path())
        .env("CARGO_TARGET_DIR", dir.path().join("target"))
        .assert()
        .code(2)
        .stdout(predicate::str::contains("all clear").not())
        .stderr(predicate::str::contains("cargo clippy could not compile"))
        .stderr(predicate::str::contains("mismatched types"));
}

/// `dep::extra` exists only under the `extra` feature.
fn feature_gated_dep(dir: &Path) {
    fs::create_dir_all(dir.join("dep/src")).unwrap();
    fs::write(
        dir.join("dep/Cargo.toml"),
        "[package]\nname = \"dep\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[features]\nextra = []\n",
    )
    .unwrap();
    fs::write(
        dir.join("dep/src/lib.rs"),
        "//! Dep.\n\n/// Returns one.\n#[cfg(feature = \"extra\")]\npub fn extra() -> u32 {\n    1\n}\n",
    )
    .unwrap();
}

#[test]
fn clippy_compiles_a_binary_without_its_dev_dependency_features() {
    // `--all-targets` also turns on `dep/extra` from the dev-dependencies.
    // The binary then built. `cargo build` fails on it with E0425.
    // comply said "all clear" on that binary.
    let dir = TempDir::new().unwrap();
    feature_gated_dep(dir.path());
    fs::write(
        dir.path().join("Cargo.toml"),
        "[workspace]\nmembers = [\"app\", \"dep\"]\nresolver = \"2\"\n",
    )
    .unwrap();
    fs::create_dir_all(dir.path().join("app/src")).unwrap();
    fs::write(
        dir.path().join("app/Cargo.toml"),
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n\
         [dependencies]\ndep = { path = \"../dep\" }\n\n\
         [dev-dependencies]\ndep = { path = \"../dep\", features = [\"extra\"] }\n",
    )
    .unwrap();
    fs::write(
        dir.path().join("app/src/main.rs"),
        "//! App.\n\nfn main() {\n    println!(\"{}\", dep::extra());\n}\n",
    )
    .unwrap();
    git(dir.path(), &["init", "-q"]);
    git(dir.path(), &["add", "."]);

    common::comply()
        .current_dir(dir.path())
        .args(["--staged", "--diff-only"])
        .env("CARGO_TARGET_DIR", dir.path().join("target"))
        .assert()
        .code(2)
        .stdout(predicate::str::contains("all clear").not())
        .stderr(predicate::str::contains("cargo clippy could not compile"))
        .stderr(predicate::str::contains("cannot find function `extra`"));
}

#[test]
fn clippy_compiles_a_crate_with_its_default_features() {
    // `--all-features` turned `dep/extra` on, a feature `cargo build` leaves off.
    let dir = TempDir::new().unwrap();
    feature_gated_dep(dir.path());
    fs::write(
        dir.path().join("Cargo.toml"),
        "[package]\nname = \"lib\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n\
         [workspace]\n\n\
         [features]\nextra = [\"dep/extra\"]\n\n\
         [dependencies]\ndep = { path = \"dep\" }\n",
    )
    .unwrap();
    fs::create_dir(dir.path().join("src")).unwrap();
    fs::write(
        dir.path().join("src/lib.rs"),
        "//! Lib.\n\n/// Returns one.\npub fn one() -> u32 {\n    dep::extra()\n}\n",
    )
    .unwrap();

    common::comply()
        .arg(dir.path())
        .env("CARGO_TARGET_DIR", dir.path().join("target"))
        .assert()
        .code(2)
        .stdout(predicate::str::contains("all clear").not())
        .stderr(predicate::str::contains("cargo clippy could not compile"))
        .stderr(predicate::str::contains("cannot find function `extra`"));
}

/// `include!` loads code using `codec` from `OUT_DIR`, like `include_proto!`.
/// The `mac` derive emits `::rt::Thing`, like strum.
/// `idle` is used nowhere.
/// `wire` builds the library `wire_codec`, like `async-stripe-billing`.
/// The `smoke` test target leaves every extern unused.
fn macro_workspace() -> TempDir {
    let dir = TempDir::new().unwrap();
    let crates: &[(&str, &str)] = &[
        (
            "Cargo.toml",
            "[workspace]\nmembers = [\"app\", \"codec\", \"rt\", \"mac\", \"idle\", \"wire\"]\nresolver = \"2\"\n",
        ),
        ("codec/src/lib.rs", "pub struct Codec;\n"),
        ("rt/src/lib.rs", "pub struct Thing;\n"),
        ("idle/src/lib.rs", "pub struct Idle;\n"),
        (
            "wire/Cargo.toml",
            "[package]\nname = \"wire\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[lib]\nname = \"wire_codec\"\n",
        ),
        ("wire/src/lib.rs", "pub struct Wire;\n"),
        ("app/tests/smoke.rs", "#[test]\nfn smoke() {}\n"),
        (
            "mac/Cargo.toml",
            "[package]\nname = \"mac\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[lib]\nproc-macro = true\n",
        ),
        (
            "mac/src/lib.rs",
            "use proc_macro::TokenStream;\n\n\
             #[proc_macro_derive(Make)]\n\
             pub fn make(input: TokenStream) -> TokenStream {\n    \
                 let text = input.to_string();\n    \
                 let name = text.split_whitespace().skip_while(|w| *w != \"struct\").nth(1).unwrap();\n    \
                 let name = name.trim_end_matches(';');\n    \
                 format!(\"impl {name} {{ pub fn thing() -> ::rt::Thing {{ ::rt::Thing }} }}\").parse().unwrap()\n\
             }\n",
        ),
        (
            "app/Cargo.toml",
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[dependencies]\n\
             codec = { path = \"../codec\" }\nrt = { path = \"../rt\" }\n\
             mac = { path = \"../mac\" }\nidle = { path = \"../idle\" }\n\
             wire = { path = \"../wire\" }\n",
        ),
        (
            "app/build.rs",
            "fn main() {\n    \
                 let out = std::env::var(\"OUT_DIR\").unwrap();\n    \
                 let code = \"pub fn codec() -> ::codec::Codec { ::codec::Codec }\\n\";\n    \
                 std::fs::write(format!(\"{out}/gen.rs\"), code).unwrap();\n\
             }\n",
        ),
        (
            "app/src/lib.rs",
            "include!(concat!(env!(\"OUT_DIR\"), \"/gen.rs\"));\n\n#[derive(mac::Make)]\npub struct Widget;\n\npub use wire_codec::Wire;\n",
        ),
    ];
    for name in ["codec", "rt", "idle"] {
        let manifest = dir.path().join(name).join("Cargo.toml");
        fs::create_dir_all(manifest.parent().unwrap()).unwrap();
        fs::write(
            manifest,
            format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n"),
        )
        .unwrap();
    }
    for (path, content) in crates {
        let path = dir.path().join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }
    dir
}

/// The `rust-unused-dep` findings of a comply run on `dir`.
fn unused_dep_findings(dir: &TempDir) -> Vec<String> {
    let output = common::comply()
        .current_dir(dir.path())
        .arg(".")
        .output()
        .unwrap();
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter(|line| line.contains("[rust-unused-dep]"))
        .map(str::to_owned)
        .collect()
}

#[test]
fn rust_unused_dep_spares_a_dependency_of_code_generated_in_out_dir() {
    // cargo-shear never reads `OUT_DIR`, so it flags `codec`.
    // Removing it would break `include!`'s generated code.
    let findings = unused_dep_findings(&macro_workspace());
    assert!(
        !findings.iter().any(|f| f.contains("`codec`")),
        "{findings:#?}"
    );
}

#[test]
fn rust_unused_dep_spares_the_runtime_crate_of_a_derive() {
    // cargo-shear never expands the derive, so it flags `rt`.
    // The emitted `::rt::Thing` needs it.
    let findings = unused_dep_findings(&macro_workspace());
    assert!(
        !findings.iter().any(|f| f.contains("`rt`")),
        "{findings:#?}"
    );
}

/// Assert `findings` hold `app`'s unused `idle` alone.
fn assert_reports_idle_alone(findings: &[String]) {
    assert_eq!(findings.len(), 1, "{findings:#?}");
    assert!(findings[0].contains("app/Cargo.toml"), "{findings:#?}");
    assert!(findings[0].contains("`idle`"), "{findings:#?}");
}

/// Append `extra` to the file at `path`.
fn append(path: &Path, extra: &str) {
    let mut text = fs::read_to_string(path).unwrap();
    text.push_str(extra);
    fs::write(path, text).unwrap();
}

#[test]
fn rust_unused_dep_still_reports_a_dependency_nothing_uses() {
    assert_reports_idle_alone(&unused_dep_findings(&macro_workspace()));
}

#[test]
fn rust_unused_dep_still_reports_a_dependency_another_one_pulls_in() {
    // cargo keeps quiet on `idle` once `hub` pulls it in.
    let dir = macro_workspace();
    let root = dir.path();
    fs::create_dir_all(root.join("hub/src")).unwrap();
    fs::write(
        root.join("hub/Cargo.toml"),
        "[package]\nname = \"hub\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n\
         [dependencies]\nidle = { path = \"../idle\" }\n",
    )
    .unwrap();
    fs::write(root.join("hub/src/lib.rs"), "pub use idle::Idle;\n").unwrap();
    let members = fs::read_to_string(root.join("Cargo.toml")).unwrap();
    fs::write(
        root.join("Cargo.toml"),
        members.replace("\"wire\"]", "\"wire\", \"hub\"]"),
    )
    .unwrap();
    append(
        &root.join("app/Cargo.toml"),
        "hub = { path = \"../hub\" }\n",
    );
    append(&root.join("app/src/lib.rs"), "pub use hub::Idle;\n");
    assert_reports_idle_alone(&unused_dep_findings(&dir));
}

#[test]
fn rust_unused_dep_still_reports_a_dependency_when_cargo_allows_its_lint() {
    // cargo then keeps quiet on `idle` too.
    // From cargo 1.100, nothing proves `codec` or `rt` used either.
    let dir = macro_workspace();
    append(
        &dir.path().join("app/Cargo.toml"),
        "\n[lints.cargo]\nunused_dependencies = \"allow\"\n",
    );
    let findings = unused_dep_findings(&dir);
    assert!(
        findings
            .iter()
            .any(|f| f.contains("app/Cargo.toml") && f.contains("`idle`")),
        "{findings:#?}"
    );
}

/// The `react-no-sort-for-extrema` findings on a file holding `source`.
fn sort_for_extrema_findings(source: &str) -> Vec<String> {
    let (dir, _path) = write_ts_file("extrema.ts", source);
    let output = common::comply()
        .arg("rules")
        .arg("react-no-sort-for-extrema")
        .arg(dir.path())
        .output()
        .unwrap();
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter(|line| line.contains("[react-no-sort-for-extrema]"))
        .map(str::to_owned)
        .collect()
}

/// `body` sorts `a` only to read one end of it.
fn assert_extremum_flagged(body: &str) {
    let source = format!("export const pick = (a: number[]) => {body};\n");
    let findings = sort_for_extrema_findings(&source);
    assert_eq!(findings.len(), 1, "{body}: {findings:#?}");
}

#[test]
fn sort_for_extrema_flags_to_sorted_at_index_zero() {
    assert_extremum_flagged("a.toSorted((x, y) => x - y)[0]");
}

#[test]
fn sort_for_extrema_flags_to_sorted_at_the_last_index() {
    assert_extremum_flagged("a.toSorted((x, y) => x - y)[a.length - 1]");
}

#[test]
fn sort_for_extrema_flags_to_sorted_then_at_zero() {
    assert_extremum_flagged("a.toSorted((x, y) => x - y).at(0)");
}

#[test]
fn sort_for_extrema_flags_to_sorted_then_at_minus_one() {
    assert_extremum_flagged("a.toSorted((x, y) => x - y).at(-1)");
}

#[test]
fn sort_for_extrema_flags_sort_then_at_zero() {
    assert_extremum_flagged("[...a].sort((x, y) => x - y).at(0)");
}

#[test]
fn sort_for_extrema_flags_sort_then_at_minus_one() {
    assert_extremum_flagged("[...a].sort((x, y) => x - y).at(-1)");
}

#[test]
fn sort_for_extrema_flags_a_to_sorted_binding_read_at_one_end() {
    assert_extremum_flagged(
        "{ const sorted = a.toSorted((x, y) => x - y); return sorted.at(-1); }",
    );
}

#[test]
fn sort_for_extrema_spares_a_to_sorted_array_kept_whole() {
    // The code reads the whole sorted order.
    // A single pass cannot replace it.
    let source = "\
export const ranked = (a: number[]) => a.toSorted((x, y) => x - y);
export function report(a: number[]) {
  const sorted = a.toSorted((x, y) => x - y);
  return { min: sorted.at(0), all: sorted };
}
";
    let findings = sort_for_extrema_findings(source);
    assert!(findings.is_empty(), "{findings:#?}");
}

#[test]
fn sort_for_extrema_spares_a_to_sorted_read_in_the_middle() {
    // A median or a rank needs the sort.
    let source = "\
export const second = (a: number[]) => a.toSorted((x, y) => x - y)[1];
export const median = (a: number[]) => a.toSorted((x, y) => x - y).at(a.length >> 1);
export const runnerUp = (a: number[]) => a.toSorted((x, y) => x - y).at(-2);
export const nth = (a: number[], i: number) => a.toSorted((x, y) => x - y).at(i);
";
    let findings = sort_for_extrema_findings(source);
    assert!(findings.is_empty(), "{findings:#?}");
}

/// The findings of `rule` on a file `name` holding `source`.
fn rule_findings(rule: &str, name: &str, source: &str) -> Vec<String> {
    let (dir, _path) = write_ts_file(name, source);
    let output = common::comply()
        .arg("rules")
        .arg(rule)
        .arg(dir.path())
        .output()
        .unwrap();
    let tag = format!("[{rule}]");
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter(|line| line.contains(&tag))
        .map(str::to_owned)
        .collect()
}

#[test]
fn sort_without_comparator_also_covers_to_sorted() {
    // `toSorted()` sorts by string too: `[10, 2, 1]` gives `[1, 10, 2]`.
    let source = "\
export const bad = (a: number[]) => a.toSorted();
export const good = (a: number[]) => a.toSorted((x, y) => x - y);
";
    let findings = rule_findings("no-sort-without-comparator", "sorted.ts", source);
    assert_eq!(findings.len(), 1, "{findings:#?}");
    assert!(findings[0].contains("sorted.ts:1:"), "{findings:#?}");
}

#[test]
fn for_in_iterable_also_covers_the_copying_array_methods() {
    let source = "\
export function keys(a: number[]) {
  for (const k in a.toSorted((x, y) => x - y)) console.log(k);
  for (const k in a.toReversed()) console.log(k);
  for (const k in a.toSpliced(0, 1)) console.log(k);
}
";
    let findings = rule_findings("no-for-in-iterable", "keys.ts", source);
    assert_eq!(findings.len(), 3, "{findings:#?}");
}

#[test]
fn vue_filter_sort_in_template_also_covers_to_sorted() {
    let source = "\
<template>
  <ul>
    <li v-for=\"item in items.toSorted(byName)\" :key=\"item.id\">{{ item.name }}</li>
  </ul>
</template>
";
    let findings = rule_findings("vue-no-filter-sort-in-template", "List.vue", source);
    assert_eq!(findings.len(), 1, "{findings:#?}");
}

/// The `no-manual-rtl-cleanup` findings on a Vitest project.
/// `files` seeds it beside a spec that imports `cleanup`.
fn rtl_cleanup_findings(files: &[(&str, &str)]) -> Vec<String> {
    let dir = TempDir::new().unwrap();
    common::without_type_aware_rules(dir.path());
    let seeded = [
        (
            "package.json",
            r#"{"name":"console","devDependencies":{"vitest":"^3","@testing-library/react":"^16"}}"#,
        ),
        (
            "src/App.test.tsx",
            "import { cleanup, render } from '@testing-library/react';\n\
             import { afterEach, it } from 'vitest';\n\n\
             afterEach(cleanup);\n\n\
             it('renders', () => {\n  render(null);\n});\n",
        ),
    ];
    for (path, content) in seeded.iter().chain(files) {
        let path = dir.path().join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }
    let output = common::comply()
        .arg("rules")
        .arg("no-manual-rtl-cleanup")
        .arg(dir.path())
        .output()
        .unwrap();
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter(|line| line.contains("[no-manual-rtl-cleanup]"))
        .map(str::to_owned)
        .collect()
}

/// A `vitest.config.ts` whose `test` block holds `test_options`.
fn vitest_config(test_options: &str) -> String {
    format!(
        "import {{ defineConfig }} from 'vitest/config';\n\n\
         export default defineConfig({{\n  test: {{\n    environment: 'node',\n{test_options}  }},\n}});\n"
    )
}

#[test]
fn rtl_cleanup_spares_a_manual_cleanup_under_globals_false() {
    // The console's shape: RTL sees no global `afterEach`.
    // It registers no cleanup, so the spec must.
    let config = vitest_config("    globals: false,\n    setupFiles: ['./vitest.setup.ts'],\n");
    let findings = rtl_cleanup_findings(&[
        ("vitest.config.ts", &config),
        ("vitest.setup.ts", "globalThis.window = {};\n"),
    ]);
    assert!(findings.is_empty(), "{findings:#?}");
}

#[test]
fn rtl_cleanup_flags_a_manual_cleanup_under_globals_true() {
    let config = vitest_config("    globals: true,\n");
    let findings = rtl_cleanup_findings(&[("vitest.config.ts", &config)]);
    assert_eq!(findings.len(), 1, "{findings:#?}");
    assert!(
        findings[0].contains("`test.globals: true` in `vitest.config.ts`"),
        "{findings:#?}"
    );
}

#[test]
fn rtl_cleanup_flags_a_cleanup_a_setup_file_already_runs() {
    let config = vitest_config("    setupFiles: './vitest.setup.ts',\n");
    let setup = "import { cleanup } from '@testing-library/react';\n\
                 import { afterEach } from 'vitest';\n\n\
                 afterEach(cleanup);\n";
    let findings =
        rtl_cleanup_findings(&[("vitest.config.ts", &config), ("vitest.setup.ts", setup)]);
    assert_eq!(findings.len(), 1, "{findings:#?}");
    assert!(findings[0].contains("`vitest.setup.ts`"), "{findings:#?}");
}

#[test]
fn rtl_cleanup_keeps_flagging_without_a_config_and_says_so() {
    let findings = rtl_cleanup_findings(&[]);
    assert_eq!(findings.len(), 1, "{findings:#?}");
    assert!(findings[0].contains("no Vitest config"), "{findings:#?}");
}

#[test]
fn rtl_cleanup_keeps_flagging_an_unreadable_config_and_says_so() {
    let config = "import { shared } from './shared';\n\nexport default shared('node');\n";
    let findings = rtl_cleanup_findings(&[("vitest.config.ts", config)]);
    assert_eq!(findings.len(), 1, "{findings:#?}");
    assert!(findings[0].contains("could not confirm"), "{findings:#?}");
}

#[test]
fn range_scan_keeps_type_aware_findings_in_a_subdirectory_package() {
    // A monorepo with its TypeScript package in `console/`.
    // A range scan must keep the type-aware oxlint findings.
    // No tsconfig: the sidecar rules opt out, oxlint still runs.
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    git(root, &["init", "-q"]);
    git(root, &["config", "user.email", "test@example.com"]);
    git(root, &["config", "user.name", "test"]);
    fs::write(
        root.join("package.json"),
        "{\"name\":\"mono\",\"private\":true}\n",
    )
    .unwrap();
    fs::create_dir_all(root.join("console/src")).unwrap();
    fs::write(
        root.join("console/package.json"),
        "{\"name\":\"console\",\"private\":true}\n",
    )
    .unwrap();
    fs::write(root.join("console/src/a.ts"), "export const one = 1;\n").unwrap();
    // The opt-out sits at the root: both launches read it.
    common::without_type_aware_rules(root);
    git(root, &["add", "-A"]);
    git(root, &["commit", "-qm", "base"]);
    fs::write(
        root.join("console/src/a.ts"),
        "export function double(count: number) {\n  return count * 2;\n}\n",
    )
    .unwrap();
    git(root, &["commit", "-qam", "change"]);

    for cwd in [root.to_path_buf(), root.join("console")] {
        common::comply()
            .current_dir(&cwd)
            .args(["--range", "HEAD~1", "HEAD"])
            .assert()
            .code(1)
            .stdout(predicate::str::contains(
                "typescript(explicit-function-return-type)",
            ));
    }
}

/// Breaks `dockerfile-no-maintainer`, with no subprocess linter involved.
const MAINTAINER_DOCKERFILE: &str = "FROM alpine:3.20.3\nMAINTAINER someone\n";

/// Stdout of `comply <args>` launched from `cwd`.
fn lint_from(cwd: &Path, args: &[&str]) -> String {
    let output = common::comply()
        .current_dir(cwd)
        .args(args)
        .output()
        .unwrap();
    String::from_utf8(output.stdout).unwrap()
}

/// Sorted `(canonical path, line, rule)` of `comply --json <target>` from `cwd`.
fn verdict(cwd: &Path, target: &Path) -> Vec<(PathBuf, u64, String)> {
    let output = common::comply()
        .current_dir(cwd)
        .arg("--json")
        .arg(target)
        .output()
        .unwrap();
    let findings: Vec<serde_json::Value> = serde_json::from_slice(&output.stdout).unwrap();
    let mut verdict: Vec<_> = findings
        .iter()
        .map(|finding| {
            let path = cwd.join(finding["path"].as_str().unwrap());
            (
                path.canonicalize().unwrap(),
                finding["line"].as_u64().unwrap(),
                finding["ruleId"].as_str().unwrap().to_owned(),
            )
        })
        .collect();
    verdict.sort();
    verdict
}

/// A root config, a root override for `sub/**`, three Dockerfiles.
fn project_with_root_config() -> TempDir {
    tree(&[
        (
            "comply.toml",
            "[rules.dockerfile-require-healthcheck]\ndisabled = true\n\n\
             [overrides.\"sub/**\"]\ndisable = [\"dockerfile-no-maintainer\"]\n",
        ),
        ("Dockerfile", MAINTAINER_DOCKERFILE),
        ("sub/Dockerfile", MAINTAINER_DOCKERFILE),
        ("sub/deep/Dockerfile", MAINTAINER_DOCKERFILE),
    ])
}

#[test]
fn a_subdirectory_config_does_not_silence_the_root() {
    // `Core` lists before `Dockerfile`, in git and on APFS.
    let dir = tree(&[
        ("Dockerfile", MAINTAINER_DOCKERFILE),
        ("Core/Dockerfile", MAINTAINER_DOCKERFILE),
        (
            "Core/comply.toml",
            "[rules.dockerfile-no-maintainer]\ndisabled = true\n",
        ),
    ]);
    git(dir.path(), &["init", "-q"]);
    git(dir.path(), &["add", "-A"]);
    for args in [&["."][..], &["--staged", "--diff-only"]] {
        let stdout = lint_from(dir.path(), args);
        assert!(
            stdout.lines().any(|line| line
                .trim_start_matches("./")
                .starts_with("Dockerfile:2:1: error [dockerfile-no-maintainer]")),
            "comply {args:?}:\n{stdout}"
        );
    }
}

#[test]
fn root_overrides_apply_when_launched_from_a_subdirectory() {
    let dir = project_with_root_config();
    git(dir.path(), &["init", "-q"]);
    git(dir.path(), &["add", "-A"]);
    for args in [&["."][..], &["--staged", "--diff-only"]] {
        let stdout = lint_from(&dir.path().join("sub"), args);
        assert!(
            stdout.contains("dockerfile-require-multi-stage"),
            "comply {args:?} linted nothing:\n{stdout}"
        );
        assert!(
            !stdout.contains("dockerfile-no-maintainer"),
            "comply {args:?} ignored the override:\n{stdout}"
        );
        assert!(
            !stdout.contains("dockerfile-require-healthcheck"),
            "comply {args:?} missed the root config:\n{stdout}"
        );
    }
}

#[test]
fn a_root_config_alone_keeps_its_verdict_from_the_root() {
    let dir = project_with_root_config();
    let root = dir.path().canonicalize().unwrap();
    let expected: Vec<_> = [
        ("Dockerfile", 1, "dockerfile-require-multi-stage"),
        ("Dockerfile", 1, "dockerfile-require-non-root-user"),
        ("Dockerfile", 2, "dockerfile-no-maintainer"),
        ("sub/Dockerfile", 1, "dockerfile-require-multi-stage"),
        ("sub/Dockerfile", 1, "dockerfile-require-non-root-user"),
        ("sub/deep/Dockerfile", 1, "dockerfile-require-multi-stage"),
        ("sub/deep/Dockerfile", 1, "dockerfile-require-non-root-user"),
    ]
    .into_iter()
    .map(|(path, line, rule)| (root.join(path), line, rule.to_owned()))
    .collect();
    assert_eq!(verdict(dir.path(), Path::new(".")), expected);
}

#[test]
fn the_verdict_does_not_depend_on_the_launch_directory() {
    let dir = project_with_root_config();
    let elsewhere = TempDir::new().unwrap();
    let root = dir.path();
    let launches = [
        (root.to_path_buf(), PathBuf::from(".")),
        (root.join("sub"), PathBuf::from("..")),
        (root.join("sub/deep"), PathBuf::from("../..")),
        (elsewhere.path().to_path_buf(), root.to_path_buf()),
    ];
    let reference = verdict(root, Path::new("."));
    for (cwd, target) in &launches {
        assert_eq!(
            verdict(cwd, target),
            reference,
            "comply {} from {}",
            target.display(),
            cwd.display()
        );
    }
}

/// A package with one used and one unused dependency.
/// Only `lib/price.ts` imports `price-format`.
/// Nothing imports `stale-widget`, nor `PRICE_SCALE`.
fn store_with_one_unused_dependency() -> TempDir {
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    common::without_type_aware_rules(root);
    fs::write(
        root.join("package.json"),
        r#"{"name":"store","private":true,"dependencies":{"price-format":"1.0.0","stale-widget":"1.0.0"}}"#,
    )
    .unwrap();
    fs::create_dir_all(root.join("lib")).unwrap();
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(
        root.join("lib/price.ts"),
        "import { format } from \"price-format\";\n\
         export const PRICE_SCALE = 100;\n\
         export function price(cents: number): string {\n  return format(cents);\n}\n",
    )
    .unwrap();
    fs::write(
        root.join("src/checkout.ts"),
        "import { price } from \"../lib/price\";\n\
         export function total(cents: number): string {\n  return price(cents);\n}\n",
    )
    .unwrap();
    fs::write(
        root.join("src/index.ts"),
        "import { total } from \"./checkout\";\n\
         export const receipt = total(250);\n",
    )
    .unwrap();
    dir
}

/// Scan targets: the package, a sub-directory, one file.
/// None of the narrow ones imports `price-format` itself.
const STORE_SCAN_TARGETS: [&str; 3] = [".", "src", "src/checkout.ts"];

#[test]
fn narrow_path_scan_judges_cross_file_rules_on_the_whole_package() {
    let dir = store_with_one_unused_dependency();
    for target in STORE_SCAN_TARGETS {
        common::comply()
            .current_dir(dir.path())
            .arg(target)
            .assert()
            .stdout(predicate::str::contains("dependency `stale-widget`"))
            .stdout(predicate::str::contains("dependency `price-format`").not());
    }
    // `src/checkout.ts` imports `price`, outside the scanned file.
    common::comply()
        .current_dir(dir.path())
        .arg("lib/price.ts")
        .assert()
        .stdout(predicate::str::contains("export `PRICE_SCALE`"))
        .stdout(predicate::str::contains("export `price`").not());
}

#[test]
fn narrow_rules_scan_judges_cross_file_rules_on_the_whole_package() {
    let dir = store_with_one_unused_dependency();
    for target in STORE_SCAN_TARGETS {
        common::comply()
            .current_dir(dir.path())
            .args(["rules", "unused-dependency", target])
            .assert()
            .stdout(predicate::str::contains("dependency `stale-widget`"))
            .stdout(predicate::str::contains("dependency `price-format`").not());
    }
    common::comply()
        .current_dir(dir.path())
        .args(["rules", "dead-export", "lib/price.ts"])
        .assert()
        .stdout(predicate::str::contains("export `PRICE_SCALE`"))
        .stdout(predicate::str::contains("export `price`").not());
}

#[test]
fn narrow_path_scan_compares_its_file_with_the_whole_package() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    common::without_type_aware_rules(root);
    fs::write(
        root.join("package.json"),
        r#"{"name":"copies","private":true}"#,
    )
    .unwrap();
    fs::write(root.join("a.ts"), duplicated_module_8611()).unwrap();
    fs::write(root.join("b.ts"), duplicated_module_8611()).unwrap();

    let rules = "no-duplicate-function,no-clones,no-duplicate-comments";
    for args in [vec!["b.ts"], vec!["rules", rules, "b.ts"]] {
        let run = common::comply().current_dir(root).args(&args).assert();
        let stdout = String::from_utf8_lossy(&run.get_output().stdout).into_owned();
        for rule in rules.split(',') {
            let on_b_naming_a = format!(r"b\.ts:\d+:\d+: error \[{rule}\][^\n]*a\.ts");
            assert!(
                predicate::str::is_match(on_b_naming_a)
                    .unwrap()
                    .eval(&stdout),
                "comply {args:?} misses {rule}: {stdout}"
            );
        }
    }
}

#[test]
fn e2e_comply_keeps_the_real_rustup_and_cargo_homes() {
    // The fake `$HOME` must not hide comply's toolchain.
    let command = common::comply();
    let envs: Vec<_> = command.get_envs().collect();
    let fake_home = std::path::Path::new(env!("CARGO_TARGET_TMPDIR"));
    for var in ["RUSTUP_HOME", "CARGO_HOME"] {
        let home = envs
            .iter()
            .find(|(key, _)| *key == var)
            .and_then(|(_, value)| *value);
        let real = home.is_some_and(|home| !std::path::Path::new(home).starts_with(fake_home));
        assert!(
            real,
            "{var} must name the real home, not the fake one: {home:?}"
        );
    }
    let mut cargo = std::process::Command::new("cargo");
    cargo.arg("--version");
    for (key, value) in envs {
        match value {
            Some(value) => cargo.env(key, value),
            None => cargo.env_remove(key),
        };
    }
    let status = cargo.status();
    assert!(
        status.as_ref().is_ok_and(std::process::ExitStatus::success),
        "cargo must run under the env comply gets: {status:?}"
    );
}
