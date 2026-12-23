use std::io::{self, Stdout, Write};
use std::path::PathBuf;

use sabotenic_proto::{Filter, hex};
use sabotenic_store::{Export, Progress, ReadOnlyStore};

use super::arguments::{Arguments, UsageError, parse_number};
use super::output_file::{Existing, OutputFile};
use super::stop_flag::StopFlag;
use super::{CommandError, Finding, load_config, open_read_only, print_diagnostic};
use crate::clock::unix_now;

pub const USAGE: &str = "\
usage: sabotenic-relay export [options]

Writes the stored events as JSON lines (one event per line). The relay may be running.
Expired events are left out. Deletion requests are included.

  --config <file>       configuration file (TOML); defaults are used without it
  --output <file>       write to this file instead of the standard output; the file appears
                        only after everything has been written
  --overwrite           replace the output file if it exists
  --since <time>        only events created at or after this time (seconds since the epoch)
  --until <time>        only events created at or before this time (seconds since the epoch)
  --kinds <list>        only events of these kinds (numbers separated by commas)
  --authors <list>      only events of these public keys (hexadecimal, separated by commas)
  --help                print this help

exit status: 0 on success, 1 on failure, 2 for wrong arguments or configuration,
3 if damaged records were left out
";

const BUDGET_PER_SNAPSHOT: usize = 1024;

#[derive(Debug, PartialEq, Eq)]
struct Options {
    config: Option<PathBuf>,
    output: Option<(PathBuf, Existing)>,
    filter: Filter,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Exported {
    pub events: u64,
    pub damaged: u64,
}

enum Output {
    Standard(Stdout),
    File(OutputFile),
}

impl Output {
    fn write_all(&mut self, bytes: &[u8]) -> Result<(), CommandError> {
        match self {
            Self::Standard(output) => Ok(output.write_all(bytes)?),
            Self::File(file) => Ok(file.write_all(bytes)?),
        }
    }

    fn finish(self) -> Result<(), CommandError> {
        match self {
            Self::Standard(mut output) => Ok(output.flush()?),
            Self::File(file) => Ok(file.finish()?),
        }
    }
}

fn parse(args: &mut Arguments) -> Result<Options, UsageError> {
    let mut config = None;
    let mut output = None;
    let mut existing = Existing::Keep;
    let mut filter = Filter::default();
    while let Some(option) = args.next_option()? {
        match option.as_str() {
            "--config" => config = Some(args.path(&option)?),
            "--output" => output = Some(args.path(&option)?),
            "--overwrite" => existing = Existing::Overwrite,
            "--since" => filter.since = Some(args.parsed(&option, parse_number)?),
            "--until" => filter.until = Some(args.parsed(&option, parse_number)?),
            "--kinds" => filter.kinds = Some(args.list(&option, parse_number)?),
            "--authors" => {
                filter.authors = Some(args.list(&option, |text| hex::decode(text.as_bytes()))?);
            }
            _ => return Err(UsageError::Unknown(option)),
        }
    }
    if output.is_none() && existing == Existing::Overwrite {
        return Err(UsageError::Requires("--overwrite", "--output"));
    }
    Ok(Options {
        config,
        output: output.map(|path| (path, existing)),
        filter,
    })
}

pub fn run(args: &mut Arguments) -> Result<Finding, CommandError> {
    let options = parse(args)?;
    let config = load_config(options.config.as_deref())?;
    let store = open_read_only(&config)?;
    let (mut output, stop) = match options.output {
        Some((path, existing)) => {
            let stop = StopFlag::raised_by_signal()?;
            (Output::File(OutputFile::create(&path, existing)?), stop)
        }
        None => (Output::Standard(io::stdout()), StopFlag::default()),
    };
    let exported = export(&store, options.filter, unix_now(), &stop, |lines| {
        output.write_all(lines)
    })?;
    output.finish()?;
    print_diagnostic(format_args!("exported {} events", exported.events));
    if exported.damaged > 0 {
        print_diagnostic(format_args!(
            "left out {} damaged records",
            exported.damaged
        ));
        return Ok(Finding::Problems);
    }
    Ok(Finding::NoProblem)
}

pub fn export(
    store: &ReadOnlyStore,
    filter: Filter,
    now: u64,
    stop: &StopFlag,
    mut write: impl FnMut(&[u8]) -> Result<(), CommandError>,
) -> Result<Exported, CommandError> {
    let mut export = Export::new(filter);
    let mut events = 0;
    let mut lines = Vec::new();
    loop {
        if stop.is_raised() {
            return Err(CommandError::Stopped);
        }
        lines.clear();
        let progress = store.export_step(&mut export, now, BUDGET_PER_SNAPSHOT, |record| {
            lines.extend_from_slice(record.json());
            lines.push(b'\n');
            events += 1;
        })?;
        write(&lines)?;
        if progress == Progress::Done {
            return Ok(Exported {
                events,
                damaged: export.damaged(),
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;

    use super::*;

    fn parsed(args: &[&str]) -> Result<Options, UsageError> {
        parse(&mut Arguments::new(
            args.iter().map(OsString::from).collect(),
        ))
    }

    #[test]
    fn 引数から出力先と絞り込みの条件を読み取る() {
        let authors = format!("{},{}", "bb".repeat(32), "aa".repeat(32));
        let options = parsed(&[
            "--since",
            "10",
            "--until",
            "20",
            "--kinds",
            "7,1",
            "--authors",
            &authors,
            "--output",
            "events.jsonl",
        ]);
        let expected = Options {
            config: None,
            output: Some((PathBuf::from("events.jsonl"), Existing::Keep)),
            filter: Filter {
                since: Some(10),
                until: Some(20),
                kinds: Some(vec![1, 7]),
                authors: Some(vec![[0xaa; 32], [0xbb; 32]]),
                ..Filter::default()
            },
        };
        assert_eq!(options, Ok(expected));
    }

    #[test]
    fn 誤った引数はエラーになる() {
        for args in [
            &["--overwrite"][..],
            &["--output"],
            &["--since", "-1"],
            &["--kinds", "70000"],
            &["--authors", "aa"],
            &["--limit", "1"],
            &["events.jsonl"],
        ] {
            assert!(parsed(args).is_err(), "{args:?}");
        }
    }
}
