use std::fs;
use std::path::{Path, PathBuf};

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

pub fn repository_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("リポジトリルートを開ける")
}

pub fn files_under(dir: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    collect_files(dir, &mut files);
    files
}

fn collect_files(dir: &Path, files: &mut Vec<PathBuf>) {
    let mut entries: Vec<PathBuf> = fs::read_dir(dir)
        .expect("ディレクトリを読める")
        .map(|entry| entry.expect("ディレクトリエントリを読める").path())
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
