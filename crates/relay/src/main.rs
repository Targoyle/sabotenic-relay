//! sabotenic-relay の実行ファイル。
//!
//! 今は設定を読んで確認するところまで。本体は、プロトコル、WebSocket、保存、購読の索引の
//! 4 つのクレートがそろってから実装する。設計は `docs/architecture.md`。

use std::path::PathBuf;
use std::process::ExitCode;

use sabotenic_relay::config::Config;

const USAGE: &str = "\
使い方: sabotenic-relay [オプション]

  --config <ファイル>   設定のファイル（TOML）。無ければ既定値で動く
  --check-config        設定を読んで確認し、起動せずに終わる
  --version             バージョンを表示する
  --help                この説明を表示する
";

struct Args {
    config: Option<PathBuf>,
    check_config: bool,
}

fn parse_args() -> Result<Option<Args>, String> {
    let mut args = Args {
        config: None,
        check_config: false,
    };
    let mut it = std::env::args_os().skip(1);
    while let Some(arg) = it.next() {
        match arg.to_str() {
            Some("--config") => {
                let path = it.next().ok_or("--config にはファイルの指定が要る")?;
                args.config = Some(PathBuf::from(path));
            }
            Some("--check-config") => args.check_config = true,
            Some("--version") => {
                println!("sabotenic-relay {}", env!("CARGO_PKG_VERSION"));
                return Ok(None);
            }
            Some("--help") => {
                print!("{USAGE}");
                return Ok(None);
            }
            _ => return Err(format!("知らない引数: {}", arg.to_string_lossy())),
        }
    }
    Ok(Some(args))
}

fn main() -> ExitCode {
    let args = match parse_args() {
        Ok(Some(args)) => args,
        Ok(None) => return ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("{message}\n\n{USAGE}");
            return ExitCode::from(2);
        }
    };

    let config = match &args.config {
        Some(path) => Config::load(path),
        None => Ok(Config::default()),
    };
    let config = match config {
        Ok(config) => config,
        Err(error) => {
            eprintln!("{error}");
            return ExitCode::from(2);
        }
    };

    if args.check_config {
        println!("設定は正しい（ワーカー {} 本）", config.worker_count());
        return ExitCode::SUCCESS;
    }

    eprintln!("リレー本体はまだ実装していない（docs/architecture.md の段階 2）。");
    ExitCode::from(1)
}
