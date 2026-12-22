use std::fs;
use std::path::{Path, PathBuf};

use sabotenic_devcheck::{rust_comment_lines, shell_comment_lines};

const SKIPPED_DIRS: &[&str] = &[
    ".git",
    ".build",
    ".tools",
    ".venv",
    ".uv-cache",
    ".claude",
    ".codegraph",
    ".pytest_cache",
    ".ruff_cache",
    "__pycache__",
    "target",
    "data",
    "node_modules",
];

fn repository_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("リポジトリの直下を開ける")
}

fn collect_files(dir: &Path, files: &mut Vec<PathBuf>) {
    let mut entries: Vec<PathBuf> = fs::read_dir(dir)
        .expect("フォルダを読める")
        .map(|entry| entry.expect("項目を読める").path())
        .collect();
    entries.sort();
    for path in entries {
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("");
        if path.is_dir() {
            if !SKIPPED_DIRS.contains(&name) {
                collect_files(&path, files);
            }
        } else {
            files.push(path);
        }
    }
}

fn is_shell_script(path: &Path) -> bool {
    let in_hooks = path
        .parent()
        .and_then(|parent| parent.file_name())
        .is_some_and(|name| name == ".githooks");
    let extension = path.extension().and_then(|ext| ext.to_str());
    in_hooks || matches!(extension, Some("sh" | "bash"))
}

#[test]
fn コードとスクリプトにコメントが無い() {
    let root = repository_root();
    let mut files = Vec::new();
    collect_files(&root, &mut files);

    let mut checked = 0;
    let mut offenders = Vec::new();
    for path in files {
        let is_rust = path.extension().is_some_and(|ext| ext == "rs");
        let is_shell = is_shell_script(&path);
        if !is_rust && !is_shell {
            continue;
        }
        let source = fs::read_to_string(&path).expect("ファイルを読める");
        let lines = if is_rust {
            rust_comment_lines(&source)
        } else {
            shell_comment_lines(&source)
        };
        checked += 1;
        let shown = path
            .strip_prefix(&root)
            .unwrap_or(&path)
            .display()
            .to_string();
        offenders.extend(lines.into_iter().map(|line| format!("{shown}:{line}")));
    }

    assert!(checked > 0, "調べるファイルが 1 つも見つからない");
    assert!(
        offenders.is_empty(),
        "コメントが残っている（AGENTS.md のルール）:\n{}",
        offenders.join("\n")
    );
}

#[test]
fn rust_のコメントを見つける() {
    assert_eq!(rust_comment_lines("let a = 1; // x\nlet b = 2;\n"), [1]);
    assert_eq!(rust_comment_lines("fn f() {}\n/// 説明\nfn g() {}\n"), [2]);
    assert_eq!(rust_comment_lines("//! 先頭\n"), [1]);
    assert_eq!(rust_comment_lines("a /* x */ b\n"), [1]);
    assert_eq!(
        rust_comment_lines("a\n/* 1\n /* 2 */\n 3 */\nb // c\n"),
        [2, 5]
    );
}

#[test]
fn rust_の文字列や文字の中はコメントではない() {
    let clean = [
        "let url = \"https://example.invalid/a\";\n",
        "let s = \"a \\\" // b\";\n",
        "let s = r\"// a\";\n",
        "let s = r#\"a \" // b\"#;\n",
        "let s = br##\"/* a \"# */\"##;\n",
        "let c = '/'; let d = '/';\n",
        "let c = '\"'; let s = \"//\";\n",
        "let c = '\\''; let d = '/';\n",
        "fn f<'a>(x: &'a str) -> &'a str { x }\n",
        "let c = 'あ'; let n = 6 / 2;\n",
        "let r#type = 1; let n = r#type / 2;\n",
        "'outer: loop { break 'outer; }\n",
    ];
    for source in clean {
        assert_eq!(rust_comment_lines(source), [], "{source:?}");
    }
}

#[test]
fn rust_の文字列のあとのコメントは見つける() {
    assert_eq!(rust_comment_lines("let s = \"a\"; // b\n"), [1]);
    assert_eq!(rust_comment_lines("let s = r#\"a\"#; // b\n"), [1]);
    assert_eq!(rust_comment_lines("let s = \"a\nb\"; // c\n"), [2]);
    assert_eq!(rust_comment_lines("let c = 'a'; // b\n"), [1]);
    assert_eq!(rust_comment_lines("fn f<'a>() {} // b\n"), [1]);
}

#[test]
fn シェルのコメントを見つける() {
    assert_eq!(shell_comment_lines("#!/bin/sh\n# 説明\necho a\n"), [2]);
    assert_eq!(shell_comment_lines("#!/bin/sh\necho a # b\n"), [2]);
    assert_eq!(shell_comment_lines("# 先頭\n"), [1]);
    assert_eq!(shell_comment_lines("a; # b\n"), [1]);
}

#[test]
fn シェルの引用の中や語の途中はコメントではない() {
    let clean = [
        "#!/bin/sh\necho a\n",
        "grep -v -e '^#' file\n",
        "echo \"a # b\"\n",
        "echo $# ${#name} ${name#prefix}\n",
        "echo a#b\n",
        "echo \\# a\n",
        "echo 'a\n# b\n'\n",
    ];
    for source in clean {
        assert_eq!(shell_comment_lines(source), [], "{source:?}");
    }
}
