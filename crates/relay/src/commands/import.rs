mod check;
mod pipeline;
mod save;
#[cfg(test)]
mod tests;

use std::fmt::Write;
use std::fs::File;
use std::io::{self, BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use sabotenic_store::{Store, StoreError};

use self::check::{Checker, Limits};
use self::pipeline::Pipeline;
use self::save::Saver;
use super::arguments::{Arguments, UsageError};
use super::lines::Lines;
use super::{CommandError, Finding, load_config, open_for_writing, print, print_diagnostic};
use crate::clock::unix_now;
use crate::config::Config;
use crate::moderation::ModerationError;
use crate::search::has_segments;

pub const USAGE: &str = "\
usage: sabotenic-relay import [options]

Reads events as JSON lines (one event per line), checks their ids and signatures, and stores
them. The relay must be stopped. Events that are already stored are left as they are, so an
interrupted import can be run again.

  --config <file>       configuration file (TOML); defaults are used without it
  --input <file>        read this file instead of the standard input
  --apply-limits        also refuse the events that the relay would refuse because of [limits]
                        (except for limits.created_at_past_secs)
  --help                print this help

exit status: 0 on success, 1 on failure, 2 for wrong arguments or configuration,
3 if some lines were invalid or some requests to vanish could not be applied
";

const LEAST_MAX_LINE_BYTES: usize = 1024 * 1024;
const MAX_BUDGET: usize = 32_768;

#[derive(Debug, thiserror::Error)]
pub enum ImportError {
    #[error("cannot open the input file ({path}): {source}")]
    OpenInput { path: PathBuf, source: io::Error },
    #[error(transparent)]
    Moderation(#[from] ModerationError),
    #[error("cannot read the input: {0}")]
    Read(io::Error),
    #[error("cannot start a thread: {0}")]
    Spawn(io::Error),
    #[error("a thread stopped unexpectedly")]
    ThreadStopped,
    #[error("cannot write to the database: {0}")]
    Store(#[from] StoreError),
    #[error("the database is full; raise storage.map_size_mib and run the import again")]
    Full,
    #[error("cannot check the search index folder ({path}): {source}")]
    SearchFolder { path: PathBuf, source: io::Error },
    #[error(
        "the database is empty, but the search index folder ({0}) has the index of another database; delete the folder and run the import again"
    )]
    SearchIndexOfAnotherDatabase(PathBuf),
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Tally {
    pub stored: u64,
    pub already_stored: u64,
    pub superseded: u64,
    pub deleted: u64,
    pub vanished: u64,
    pub expired: u64,
    pub ephemeral: u64,
    pub refused_by_limits: u64,
    pub vanish_requests_over_limit: u64,
    pub invalid: u64,
}

impl Tally {
    fn report(&self) -> String {
        let mut text = String::new();
        for (name, count) in [
            ("stored", self.stored),
            ("already stored", self.already_stored),
            ("older than a stored version", self.superseded),
            ("deleted by a deletion request", self.deleted),
            ("erased by a request to vanish", self.vanished),
            ("expired", self.expired),
            ("ephemeral", self.ephemeral),
            ("refused by limits", self.refused_by_limits),
            (
                "requests to vanish that could not be applied",
                self.vanish_requests_over_limit,
            ),
            ("invalid lines", self.invalid),
        ] {
            let _ = writeln!(text, "{name}: {count}");
        }
        text
    }

    fn finding(&self) -> Finding {
        match self.invalid + self.vanish_requests_over_limit {
            0 => Finding::NoProblem,
            _ => Finding::Problems,
        }
    }
}

#[derive(Debug, Default)]
struct Options {
    config: Option<PathBuf>,
    input: Option<PathBuf>,
    apply_limits: bool,
}

fn parse(args: &mut Arguments) -> Result<Options, UsageError> {
    let mut options = Options::default();
    while let Some(option) = args.next_option()? {
        match option.as_str() {
            "--config" => options.config = Some(args.path(&option)?),
            "--input" => options.input = Some(args.path(&option)?),
            "--apply-limits" => options.apply_limits = true,
            _ => return Err(UsageError::Unknown(option)),
        }
    }
    Ok(options)
}

pub fn run(args: &mut Arguments) -> Result<Finding, CommandError> {
    let options = parse(args)?;
    let config = load_config(options.config.as_deref())?;
    let input = open_input(options.input)?;
    let store = open_for_writing(&config)?;
    refuse_index_of_another_database(&store, &config.search_path())?;
    let limits = match options.apply_limits {
        true => Limits::of_relay(&config).map_err(ImportError::from)?,
        false => Limits::least(),
    };
    let import = Import {
        limits,
        threads: config.worker_count(),
        max_line_bytes: config.limits.max_message_bytes.max(LEAST_MAX_LINE_BYTES),
        budget: config.max_write_budget().min(MAX_BUDGET),
        now: unix_now(),
        config: Arc::new(config),
    };
    let mut tally = Tally::default();
    let result = import.run(&store, input, &mut tally, |line, reason| {
        print_diagnostic(format_args!("line {line}: {reason}"));
    });
    let printed = print(&tally.report());
    result?;
    printed?;
    Ok(tally.finding())
}

type Input = Box<dyn BufRead + Send>;

fn open_input(path: Option<PathBuf>) -> Result<Input, ImportError> {
    let Some(path) = path else {
        return Ok(Box::new(BufReader::new(io::stdin())));
    };
    match File::open(&path) {
        Ok(file) => Ok(Box::new(BufReader::new(file))),
        Err(source) => Err(ImportError::OpenInput { path, source }),
    }
}

fn refuse_index_of_another_database(store: &Store, folder: &Path) -> Result<(), ImportError> {
    let stats = store.stats()?;
    if stats.events > 0 || stats.removing > 0 {
        return Ok(());
    }
    match has_segments(folder) {
        Ok(false) => Ok(()),
        Ok(true) => Err(ImportError::SearchIndexOfAnotherDatabase(folder.to_owned())),
        Err(source) => Err(ImportError::SearchFolder {
            path: folder.to_owned(),
            source,
        }),
    }
}

#[derive(Debug, Clone)]
struct Import {
    config: Arc<Config>,
    limits: Limits,
    threads: usize,
    max_line_bytes: usize,
    budget: usize,
    now: u64,
}

impl Import {
    fn run(
        self,
        store: &Store,
        input: impl BufRead + Send + 'static,
        tally: &mut Tally,
        mut report: impl FnMut(u64, &str),
    ) -> Result<(), ImportError> {
        let checker = Arc::new(Checker {
            store: store.clone(),
            config: self.config,
            limits: self.limits,
            max_line_bytes: self.max_line_bytes,
            now: self.now,
        });
        let lines = Lines::new(input, self.max_line_bytes);
        let mut pipeline = Pipeline::start(lines, &checker, self.threads)?;
        let mut saver = Saver::new(store, self.budget, self.now);
        while let Some(chunk) = pipeline.next_chunk() {
            for checked in chunk {
                saver.take(checked?, tally, &mut report)?;
            }
        }
        let read_to_end = pipeline.finish();
        saver.finish(tally, &mut report)?;
        read_to_end
    }
}
