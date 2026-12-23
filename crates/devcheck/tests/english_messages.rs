mod common;

use std::fs;
use std::path::Path;

use sabotenic_devcheck::rust_non_ascii_string_lines_outside_tests as offending_lines;

use crate::common::{files_under, repository_root};

const THIS_CRATE: &str = "devcheck";
const TEST_FOLDERS: &[&str] = &["tests", "benches"];
const TEST_FILES: &[&str] = &["tests.rs", "test_support.rs"];

fn can_reach_the_log(path_in_crates: &Path) -> bool {
    let mut names = path_in_crates.iter().filter_map(|name| name.to_str());
    path_in_crates.extension().is_some_and(|ext| ext == "rs")
        && names.next() != Some(THIS_CRATE)
        && names.all(|name| !TEST_FOLDERS.contains(&name) && !TEST_FILES.contains(&name))
}

#[test]
fn テスト以外のコードに非_ascii_文字列が無い() {
    let crates = repository_root().join("crates");
    let mut checked = 0;
    let mut offenders = Vec::new();
    for path in files_under(&crates) {
        let shown = path.strip_prefix(&crates).unwrap_or(&path);
        if !can_reach_the_log(shown) {
            continue;
        }
        let source = fs::read_to_string(&path).expect("ファイルを読める");
        checked += 1;
        offenders.extend(
            offending_lines(&source)
                .into_iter()
                .map(|line| format!("crates/{}:{line}", shown.display())),
        );
    }

    assert!(checked > 0, "検査対象のファイルが 1 つも見つからない");
    assert!(
        offenders.is_empty(),
        "非 ASCII 文字を含む文字列が残っている（ログとエラー文言は英語で書く）:\n{}",
        offenders.join("\n")
    );
}

#[test]
fn 検査対象はテストとベンチマークとこのクレート以外の_rust_ファイル() {
    for path in [
        "relay/src/main.rs",
        "relay/src/search/query.rs",
        "x/build.rs",
    ] {
        assert!(can_reach_the_log(Path::new(path)), "{path}");
    }
    for path in [
        "relay/src/search/tests.rs",
        "relay/src/test_support.rs",
        "relay/tests/relay/main.rs",
        "store/benches/store.rs",
        "devcheck/src/lib.rs",
        "relay/assets/search.html",
        "relay/README.md",
    ] {
        assert!(!can_reach_the_log(Path::new(path)), "{path}");
    }
}

#[test]
fn 文字列リテラルの開始行を検出する() {
    for (source, lines) in [
        ("fn f() {\n    info!(%error, \"誤り\");\n}\n", vec![2]),
        ("const A: &str = \"\\\n一\n二\";\nf(\"三\");\n", vec![1, 4]),
        ("f(r\"あ\", r#\"\"い\"\"#);\ng(c\"う\");\n", vec![1, 1, 2]),
        ("#[error(\"誤り: {0}\")]\nstruct A(u8);\n", vec![1]),
        ("f(\"\\\"あ\"); g(\"a\");\n", vec![1]),
    ] {
        assert_eq!(offending_lines(source), lines, "{source:?}");
    }
}

#[test]
fn 文字リテラルと識別子とコメントは文字列として扱わない() {
    for source in [
        "let c = 'あ'; let d = '\"'; f(\"a\"); let e = 'い';\n",
        "fn 名前<'a>() { r#type(\"a\"); }\n",
        "f(\"a\"); // \"あ\"\n/* \"い\" */\n",
    ] {
        assert_eq!(offending_lines(source), [], "{source:?}");
    }
}

#[test]
fn cfg_test_ブロックは末尾までスキップする() {
    for (source, lines) in [
        (
            "#[cfg(test)]\nmod tests {\n    fn f() { g(\"あ\"); }\n}\n",
            vec![],
        ),
        ("#[cfg(test)]\nmod tests;\nf(\"あ\");\n", vec![3]),
        (
            "#[cfg(test)]\n#[allow(a, b)]\nfn f() -> A<B, C> {\n    g(\"あ\")\n}\nh(\"い\");\n",
            vec![6],
        ),
        (
            "struct A {\n    #[cfg(test)]\n    a: u8,\n}\nf(\"あ\");\n",
            vec![5],
        ),
        (
            "A {\n    #[cfg(test)]\n    a: \"あ\",\n    b: \"い\",\n}\n",
            vec![4],
        ),
        (
            "A {\n    #[cfg(test)]\n    a: \"あ\"\n}\nf(\"い\");\n",
            vec![5],
        ),
        (
            "#[cfg(test)]\nlet a: A<B, C> = f(\"あ\");\ng(\"い\");\n",
            vec![3],
        ),
    ] {
        assert_eq!(offending_lines(source), lines, "{source:?}");
    }
}

#[test]
fn cfg_test_以外のコードはスキップしない() {
    for source in [
        "#[cfg(not(test))]\nfn f() { g(\"あ\"); }\n",
        "#[cfg(unix)]\nfn f() { g(\"あ\"); }\n",
        "#[cfg(any(test, unix))]\nfn f() { g(\"あ\"); }\n",
    ] {
        assert_eq!(offending_lines(source), [2], "{source:?}");
    }
}
