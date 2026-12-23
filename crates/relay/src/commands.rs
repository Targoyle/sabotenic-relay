mod arguments;
mod check_database;
mod database_stats;
mod export;
mod import;
mod lines;
mod output_file;
mod stop_flag;

use std::ffi::{OsStr, OsString};
use std::fmt::Display;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use sabotenic_store::{ReadOnlyStore, Store, StoreError};

use self::arguments::{Arguments, UsageError};
use self::import::ImportError;
use self::output_file::OutputError;
use crate::config::{Config, ConfigError};
use crate::relay::store_options;

const EXIT_FAILED: u8 = 1;
const EXIT_WRONG_USAGE: u8 = 2;
const EXIT_FOUND_PROBLEMS: u8 = 3;

pub const SUMMARY: &str = "\
commands (run `sabotenic-relay <command> --help` for the options):
  export                write the stored events as JSON lines; works while the relay is running
  import                store events from JSON lines; the relay must be stopped
  check-database        check the database for corruption without changing it
  database-stats        print the number of events per kind and the disk usage
";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Command {
    Export,
    Import,
    CheckDatabase,
    DatabaseStats,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Finding {
    NoProblem,
    Problems,
}

#[derive(Debug, thiserror::Error)]
enum CommandError {
    #[error(transparent)]
    Usage(#[from] UsageError),
    #[error(transparent)]
    Config(#[from] ConfigError),
    #[error("cannot open the database ({path}): {source}")]
    Open { path: PathBuf, source: StoreError },
    #[error("another process is using the database ({0}); stop the relay first")]
    InUse(PathBuf),
    #[error("cannot read the database: {0}")]
    Store(#[from] StoreError),
    #[error(transparent)]
    Output(#[from] OutputError),
    #[error("cannot write the output: {0}")]
    Write(#[from] io::Error),
    #[error("stopped by a signal before finishing")]
    Stopped,
    #[error(transparent)]
    Import(#[from] ImportError),
}

impl Command {
    pub fn named(name: &OsStr) -> Option<Self> {
        match name.to_str()? {
            "export" => Some(Self::Export),
            "import" => Some(Self::Import),
            "check-database" => Some(Self::CheckDatabase),
            "database-stats" => Some(Self::DatabaseStats),
            _ => None,
        }
    }

    fn usage(self) -> &'static str {
        match self {
            Self::Export => export::USAGE,
            Self::Import => import::USAGE,
            Self::CheckDatabase => check_database::USAGE,
            Self::DatabaseStats => database_stats::USAGE,
        }
    }

    fn result(self, args: Vec<OsString>) -> Result<Finding, CommandError> {
        if args.iter().any(|arg| arg == "--help") {
            print(self.usage())?;
            return Ok(Finding::NoProblem);
        }
        let mut args = Arguments::new(args);
        match self {
            Self::Export => export::run(&mut args),
            Self::Import => import::run(&mut args),
            Self::CheckDatabase => check_database::run(&mut args),
            Self::DatabaseStats => database_stats::run(&mut args),
        }
    }

    pub fn run(self, args: impl IntoIterator<Item = OsString>) -> ExitCode {
        match self.result(args.into_iter().collect()) {
            Ok(Finding::NoProblem) => ExitCode::SUCCESS,
            Ok(Finding::Problems) => ExitCode::from(EXIT_FOUND_PROBLEMS),
            Err(error @ CommandError::Usage(_)) => {
                print_diagnostic(format_args!("{error}\n\n{}", self.usage()));
                ExitCode::from(EXIT_WRONG_USAGE)
            }
            Err(error @ CommandError::Config(_)) => {
                print_diagnostic(&error);
                ExitCode::from(EXIT_WRONG_USAGE)
            }
            Err(error) => {
                print_diagnostic(&error);
                ExitCode::from(EXIT_FAILED)
            }
        }
    }
}

pub fn show(text: &str) -> ExitCode {
    match print(text) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            print_diagnostic(error);
            ExitCode::from(EXIT_FAILED)
        }
    }
}

fn print(text: &str) -> Result<(), CommandError> {
    let mut output = io::stdout().lock();
    output.write_all(text.as_bytes())?;
    Ok(output.flush()?)
}

pub fn print_diagnostic(text: impl Display) {
    let _ = writeln!(io::stderr(), "{text}");
}

fn load_config(path: Option<&Path>) -> Result<Config, ConfigError> {
    path.map_or_else(|| Ok(Config::default()), Config::load)
}

fn parse_config_only(args: &mut Arguments) -> Result<Config, CommandError> {
    let mut path = None;
    while let Some(option) = args.next_option()? {
        match option.as_str() {
            "--config" => path = Some(args.path(&option)?),
            _ => return Err(UsageError::Unknown(option).into()),
        }
    }
    Ok(load_config(path.as_deref())?)
}

fn open_read_only(config: &Config) -> Result<ReadOnlyStore, CommandError> {
    let path = &config.storage.path;
    ReadOnlyStore::open(path, &store_options(config)).map_err(|source| CommandError::Open {
        path: path.clone(),
        source,
    })
}

fn open_for_writing(config: &Config) -> Result<Store, CommandError> {
    let path = &config.storage.path;
    Store::open(path, &store_options(config)).map_err(|error| match error {
        StoreError::InUse => CommandError::InUse(path.clone()),
        source => CommandError::Open {
            path: path.clone(),
            source,
        },
    })
}
