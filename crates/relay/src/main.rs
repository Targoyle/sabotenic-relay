#![forbid(unsafe_code)]

use std::io::IsTerminal;
use std::path::PathBuf;
use std::process::ExitCode;

use sabotenic_relay::config::{Config, LogLevel};
use sabotenic_relay::signal::wait_for_stop_request;
use sabotenic_relay::{Relay, version};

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
                println!("sabotenic-relay {}", version());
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
    let config = match config.and_then(|config| config.check_files().map(|()| config)) {
        Ok(config) => config,
        Err(error) => {
            eprintln!("{error}");
            return ExitCode::from(2);
        }
    };

    if args.check_config {
        println!("設定は正しい（ワーカー {} 本）", config.worker_count());
        for warning in config.warnings() {
            println!("注意: {warning}");
        }
        return ExitCode::SUCCESS;
    }

    init_logging(config.log.level);
    match run(config) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            tracing::error!(%error, "異常終了");
            ExitCode::FAILURE
        }
    }
}

fn run(config: Config) -> Result<(), Box<dyn std::error::Error>> {
    let workers = config.worker_count();
    for warning in config.warnings() {
        tracing::warn!("{warning}");
    }
    let relay = Relay::start(config)?;
    tracing::info!(address = %relay.local_addr(), workers, "待ち受けを始めた");
    wait_for_stop_request()?;
    tracing::info!("終了の合図を受けた。書きかけを終えてから止まる");
    relay.stop()?;
    tracing::info!("止まった");
    Ok(())
}

fn init_logging(level: LogLevel) {
    let level = match level {
        LogLevel::Error => tracing::Level::ERROR,
        LogLevel::Warn => tracing::Level::WARN,
        LogLevel::Info => tracing::Level::INFO,
        LogLevel::Debug => tracing::Level::DEBUG,
        LogLevel::Trace => tracing::Level::TRACE,
    };
    tracing_subscriber::fmt()
        .with_max_level(level)
        .with_writer(std::io::stderr)
        .with_ansi(std::io::stderr().is_terminal())
        .init();
}
