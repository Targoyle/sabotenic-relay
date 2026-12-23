use sabotenic_store::StoreError;

use super::arguments::Arguments;
use super::{CommandError, Finding, open_read_only, parse_config_only, print};

pub const USAGE: &str = "\
usage: sabotenic-relay check-database [options]

Checks that the records and the indexes of the database agree. Nothing is changed, and the
relay may be running. The relay cannot reuse freed disk space until the check ends.

  --config <file>       configuration file (TOML); defaults are used without it
  --help                print this help

exit status: 0 if no problem was found, 1 on failure, 2 for wrong arguments or configuration,
3 if a problem was found
";

pub fn run(args: &mut Arguments) -> Result<Finding, CommandError> {
    let config = parse_config_only(args)?;
    let store = open_read_only(&config)?;
    print(&format!("events: {}\n", store.stats()?.events))?;
    match store.verify() {
        Ok(()) => {
            print("no problem was found\n")?;
            Ok(Finding::NoProblem)
        }
        Err(StoreError::Corrupt(problem)) => {
            print(&format!("problem: {problem}\n"))?;
            Ok(Finding::Problems)
        }
        Err(error) => Err(error.into()),
    }
}
