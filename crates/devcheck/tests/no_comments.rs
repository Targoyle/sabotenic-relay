use std::fs;
use std::path::{Path, PathBuf};

use sabotenic_devcheck::{
    css_comment_lines, html_comment_lines, javascript_comment_lines, rust_comment_lines,
    shell_comment_lines,
};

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

fn comment_finder(path: &Path) -> Option<fn(&str) -> Vec<usize>> {
    if is_shell_script(path) {
        return Some(shell_comment_lines);
    }
    match path.extension()?.to_str()? {
        "rs" => Some(rust_comment_lines),
        "html" => Some(html_comment_lines),
        "css" => Some(css_comment_lines),
        "js" => Some(javascript_comment_lines),
        _ => None,
    }
}

#[test]
fn コードとスクリプトにコメントが無い() {
    let root = repository_root();
    let mut files = Vec::new();
    collect_files(&root, &mut files);

    let mut checked = 0;
    let mut offenders = Vec::new();
    for path in files {
        let Some(find_comments) = comment_finder(&path) else {
            continue;
        };
        let source = fs::read_to_string(&path).expect("ファイルを読める");
        let lines = find_comments(&source);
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

#[test]
fn 調べる対象は_拡張子で決まる() {
    for name in [
        "a.rs",
        "a.html",
        "a.css",
        "a.js",
        "a.sh",
        ".githooks/pre-commit",
    ] {
        assert!(comment_finder(Path::new(name)).is_some(), "{name}");
    }
    for name in ["a.toml", "a.md", "a.json", "js", "LICENSE"] {
        assert!(comment_finder(Path::new(name)).is_none(), "{name}");
    }
}

#[test]
fn javascript_のコメントを見つける() {
    for (source, lines) in [
        ("let a = 1; // x\nlet b;\n", vec![1]),
        ("a /* x\n */ b\n/** y */\n", vec![1, 3]),
        ("let s = \"a\"; // b\n", vec![1]),
        ("let s = `a${b}c`; // d\n", vec![1]),
        ("let s = `a\n${{ b: 1 /* c */ }}//`;\n", vec![2]),
        ("let r = /[/]/g; // b\n", vec![1]),
        ("let n = a / b; // c / d\n", vec![1]),
        ("let n = (a) / b / c; // d\n", vec![1]),
        ("let n = list[0] / 2; // d\n", vec![1]),
        ("<!-- a\n", vec![1]),
        ("let s = \"a\n// b\n", vec![2]),
    ] {
        assert_eq!(javascript_comment_lines(source), lines, "{source:?}");
    }
}

#[test]
fn javascript_の文字列_テンプレート_正規表現の中はコメントではない() {
    for source in [
        "let url = \"https://example.invalid/a\";\n",
        "let url = 'https://example.invalid/*';\n",
        "let s = \"a \\\" // b\"; let t = 'a \\' /* b';\n",
        "let url = `${secure ? \"wss:\" : \"ws:\"}//${host}/*`;\n",
        "let s = `a \\` // b ${`// ${c} //`} /* d */`;\n",
        "let s = `${{ a: { b: 1 } }.a.b}//`;\n",
        "let r = /https?:\\/\\//;\n",
        "text.replace(/[/*]+//2, '');\n",
        "return /[\\]//]/.test(a);\n",
        "let n = a / b / c;\n",
        "#!/usr/bin/env -S a//b\nlet a;\n",
    ] {
        assert_eq!(javascript_comment_lines(source), [], "{source:?}");
    }
}

#[test]
fn css_のコメントだけを見つける() {
    for (source, lines) in [
        ("a { color: red; } /* x\n */\nb {} /**/\n", vec![1, 3]),
        ("a::before { content: \"/*\"; } /* x */\n", vec![1]),
        ("a { background: url(\"a.png\") /* x */; }\n", vec![1]),
        ("a::before { content: '/* \\' */'; }\n", vec![]),
        (
            "a { background: url(https://example.invalid/*.png); }\n",
            vec![],
        ),
        ("a { background: URL( data:,/*x*/ ); }\n", vec![]),
        ("a { font: 1rem/1.5 serif; }\n", vec![]),
    ] {
        assert_eq!(css_comment_lines(source), lines, "{source:?}");
    }
}

#[test]
fn html_のコメントを_スクリプトとスタイルの中も含めて見つける() {
    for (source, lines) in [
        ("<!doctype html>\n<!-- a\n b -->\n<p>c</p>\n", vec![2]),
        ("<!-->\n<!-- a -->\n", vec![1, 2]),
        ("<? a ?>\n<![CDATA[ a ]]>\n<! a>\n", vec![1, 2, 3]),
        (
            "<p>\n<script>\nlet a; // b\n</script>\n<!-- c -->\n",
            vec![3, 5],
        ),
        ("<SCRIPT type=\"module\">\n/* a */</SCRIPT>\n", vec![2]),
        ("<style>\na {} /* b */\n</style>\n", vec![2]),
        (
            "<style>a {}</style>\n<script>let a;</script>\n<!-- b -->\n",
            vec![3],
        ),
    ] {
        assert_eq!(html_comment_lines(source), lines, "{source:?}");
    }
}

#[test]
fn html_の属性_本文_文字列の中はコメントではない() {
    for source in [
        "<!DOCTYPE html>\n<a href=\"https://example.invalid/\" title='<!-- a -->'>// b /* c */</a>\n",
        "<p>1 < 2 && 3 > 2</p>\n",
        "<title><!-- a --></title><textarea><!-- b --></textarea>\n",
        "<script>let url = \"https://example.invalid/\";</script>\n",
        "<style>a::before { content: \"/*\"; }</style><p>*/</p>\n",
    ] {
        assert_eq!(html_comment_lines(source), [], "{source:?}");
    }
}
