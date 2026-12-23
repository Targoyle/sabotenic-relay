#![forbid(unsafe_code)]

use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use sabotenic_proto::hex;
use sabotenic_relay::commands::{self, Command};
use sabotenic_relay::config::{Config, LogLevel};
use sabotenic_relay::signal::wait_for_stop_request;
use sabotenic_relay::{Relay, generate_key, version};

const USAGE: &str = "\
usage: sabotenic-relay [options]
       sabotenic-relay <command> [options]
       sabotenic-relay generate-key <file>

  --config <file>       configuration file (TOML); defaults are used without it
  --check-config        read and check the configuration, then exit without starting
  --version             print the version
  --help                print this help

  generate-key <file>   write a new secret key for server.secret_key_file to a new file,
                        and print its public key
";

enum Request {
    Relay(Args),
    GenerateKey(PathBuf),
}

struct Args {
    config: Option<PathBuf>,
    check_config: bool,
}

fn parse_args() -> Result<Option<Request>, String> {
    let mut args = Args {
        config: None,
        check_config: false,
    };
    let mut it = std::env::args_os().skip(1).peekable();
    if it.next_if(|arg| arg == "generate-key").is_some() {
        let path = it.next().ok_or("generate-key requires a file")?;
        return match it.next() {
            Some(_) => Err("generate-key takes only one file".to_owned()),
            None => Ok(Some(Request::GenerateKey(PathBuf::from(path)))),
        };
    }
    while let Some(arg) = it.next() {
        match arg.to_str() {
            Some("--config") => {
                let path = it.next().ok_or("--config requires a file")?;
                args.config = Some(PathBuf::from(path));
            }
            Some("--check-config") => args.check_config = true,
            Some("--version") => {
                println!("sabotenic-relay {}", version());
                return Ok(None);
            }
            Some("--help") => {
                print!("{USAGE}\n{}", commands::SUMMARY);
                return Ok(None);
            }
            _ => return Err(format!("unknown argument: {}", arg.to_string_lossy())),
        }
    }
    Ok(Some(Request::Relay(args)))
}

fn main() -> ExitCode {
    let mut args = std::env::args_os().skip(1);
    if let Some(command) = args.next().and_then(|name| Command::named(&name)) {
        return command.run(args);
    }

    let args = match parse_args() {
        Ok(Some(Request::Relay(args))) => args,
        Ok(Some(Request::GenerateKey(path))) => return make_key(&path),
        Ok(None) => return ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("{message}\n\n{USAGE}\n{}", commands::SUMMARY);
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
        println!(
            "configuration is valid (workers: {})",
            config.worker_count()
        );
        println!("supported NIPs: {:?}", config.nips.supported());
        for warning in config.warnings() {
            println!("warning: {warning}");
        }
        return ExitCode::SUCCESS;
    }

    init_logging(config.log.level);
    match run(config) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            tracing::error!(%error, "stopped with an error");
            ExitCode::FAILURE
        }
    }
}

fn make_key(path: &Path) -> ExitCode {
    match generate_key(path) {
        Ok(pubkey) => {
            println!("public key: {}", hex::encode(&pubkey));
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}

fn run(config: Config) -> Result<(), Box<dyn std::error::Error>> {
    let workers = config.worker_count();
    for warning in config.warnings() {
        tracing::warn!("{warning}");
    }
    let supported_nips = config.nips.supported();
    let relay = Relay::start(config)?;
    tracing::info!(nips = ?supported_nips, "supported NIPs");
    tracing::info!(address = %relay.local_addr(), workers, "started listening");
    wait_for_stop_request()?;
    tracing::info!("received a stop request; finishing pending writes before stopping");
    relay.stop()?;
    tracing::info!("stopped");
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
