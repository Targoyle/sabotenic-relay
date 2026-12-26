#![forbid(unsafe_code)]

use std::fmt::Display;
use std::io::{self, IsTerminal, Write};
use std::path::PathBuf;
use std::process::ExitCode;

use sabotenic_profiles::config::{Config, LogLevel};

const USAGE: &str = "\
usage: sabotenic-profiles --config <file> [options]

  --config <file>       configuration file (TOML)
  --check-config        read and check the configuration, then exit without starting
  --version             print the version
  --help                print this help
";
const INVALID_USE: u8 = 2;

enum Request {
    Run { config: PathBuf, only_check: bool },
    Show(String),
}

fn parse_args() -> Result<Request, String> {
    let mut config = None;
    let mut only_check = false;
    let mut args = std::env::args_os().skip(1);
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("--config") => {
                let path = args.next().ok_or("--config requires a file")?;
                config = Some(PathBuf::from(path));
            }
            Some("--check-config") => only_check = true,
            Some("--version") => {
                let version = env!("CARGO_PKG_VERSION");
                return Ok(Request::Show(format!("sabotenic-profiles {version}\n")));
            }
            Some("--help") => return Ok(Request::Show(USAGE.to_owned())),
            _ => return Err(format!("unknown argument: {}", arg.to_string_lossy())),
        }
    }
    let config = config.ok_or("--config <file> is required")?;
    Ok(Request::Run { config, only_check })
}

fn main() -> ExitCode {
    let (path, only_check) = match parse_args() {
        Ok(Request::Run { config, only_check }) => (config, only_check),
        Ok(Request::Show(text)) => return show(&text),
        Err(message) => {
            print_diagnostic(format_args!("{message}\n\n{USAGE}"));
            return ExitCode::from(INVALID_USE);
        }
    };
    let config = match Config::load(&path) {
        Ok(config) => config,
        Err(error) => {
            print_diagnostic(error);
            return ExitCode::from(INVALID_USE);
        }
    };
    if only_check {
        let sources = config.sources.len();
        return show(&format!("configuration is valid (sources: {sources})\n"));
    }
    init_logging(config.log.level);
    match run(&config) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            tracing::error!(%error, "stopped with an error");
            ExitCode::FAILURE
        }
    }
}

#[cfg(unix)]
fn run(config: &Config) -> Result<(), Box<dyn std::error::Error>> {
    use sabotenic_profiles::service::Service;
    use sabotenic_profiles::signal::StopRequests;
    use sabotenic_profiles::tls;

    let stop_requests = StopRequests::listen()?;
    let tls = tls::client_config(tls::system_roots()?)?;
    let service = Service::start(config, tls)?;
    tracing::info!(
        socket = %config.wanted.socket,
        relay = %config.relay.address,
        sources = config.sources.len(),
        "started waiting for notices"
    );
    stop_requests.wait();
    drop(service);
    tracing::info!("stopped");
    Ok(())
}

#[cfg(not(unix))]
fn run(_config: &Config) -> Result<(), Box<dyn std::error::Error>> {
    Err(
        "this program needs Unix domain sockets for datagrams, which this system does not have"
            .into(),
    )
}

fn show(text: &str) -> ExitCode {
    let mut out = io::stdout().lock();
    match out.write_all(text.as_bytes()).and_then(|()| out.flush()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(_) => ExitCode::FAILURE,
    }
}

fn print_diagnostic(message: impl Display) {
    let _ = writeln!(io::stderr(), "{message}");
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
        .with_writer(io::stderr)
        .with_ansi(io::stderr().is_terminal())
        .log_internal_errors(false)
        .init();
}
