#![forbid(unsafe_code)]

use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use sabotenic_proto::hex;
use sabotenic_relay::commands::{self, Command};
use sabotenic_relay::config::{Config, LogLevel};
use sabotenic_relay::signal::StopRequests;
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
    Show(String),
}

struct Args {
    config: Option<PathBuf>,
    check_config: bool,
}

fn parse_args() -> Result<Request, String> {
    let mut args = Args {
        config: None,
        check_config: false,
    };
    let mut it = std::env::args_os().skip(1).peekable();
    if it.next_if(|arg| arg == "generate-key").is_some() {
        let path = it.next().ok_or("generate-key requires a file")?;
        return match it.next() {
            Some(_) => Err("generate-key takes only one file".to_owned()),
            None => Ok(Request::GenerateKey(PathBuf::from(path))),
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
                return Ok(Request::Show(format!("sabotenic-relay {}\n", version())));
            }
            Some("--help") => {
                return Ok(Request::Show(format!("{USAGE}\n{}", commands::SUMMARY)));
            }
            _ => return Err(format!("unknown argument: {}", arg.to_string_lossy())),
        }
    }
    Ok(Request::Relay(args))
}

fn main() -> ExitCode {
    let mut args = std::env::args_os().skip(1);
    if let Some(command) = args.next().and_then(|name| Command::named(&name)) {
        return command.run(args);
    }

    let args = match parse_args() {
        Ok(Request::Relay(args)) => args,
        Ok(Request::GenerateKey(path)) => return make_key(&path),
        Ok(Request::Show(text)) => return commands::show(&text),
        Err(message) => {
            let summary = commands::SUMMARY;
            commands::print_diagnostic(format_args!("{message}\n\n{USAGE}\n{summary}"));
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
            commands::print_diagnostic(error);
            return ExitCode::from(2);
        }
    };

    if args.check_config {
        return commands::show(&summary_of(&config));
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

fn summary_of(config: &Config) -> String {
    let workers = config.worker_count();
    let nips = config.nips.supported();
    let mut text =
        format!("configuration is valid (workers: {workers})\nsupported NIPs: {nips:?}\n");
    for warning in config.warnings() {
        text += &format!("warning: {warning}\n");
    }
    text
}

fn make_key(path: &Path) -> ExitCode {
    match generate_key(path) {
        Ok(pubkey) => commands::show(&format!("public key: {}\n", hex::encode(&pubkey))),
        Err(error) => {
            commands::print_diagnostic(error);
            ExitCode::FAILURE
        }
    }
}

fn run(config: Config) -> Result<(), Box<dyn std::error::Error>> {
    let stop_requests = StopRequests::listen()?;
    let workers = config.worker_count();
    for warning in config.warnings() {
        tracing::warn!("{warning}");
    }
    let supported_nips = config.nips.supported();
    let relay = Relay::start(config)?;
    tracing::info!(nips = ?supported_nips, "supported NIPs");
    tracing::info!(address = %relay.local_addr(), workers, "started listening");
    stop_requests.wait();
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
        .log_internal_errors(false)
        .init();
}
