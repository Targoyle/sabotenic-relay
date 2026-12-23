use std::collections::BTreeMap;
use std::fmt::Write;

use sabotenic_store::Stats;

use super::arguments::Arguments;
use super::{CommandError, Finding, open_read_only, parse_config_only, print};

pub const USAGE: &str = "\
usage: sabotenic-relay database-stats [options]

Prints the number of events per kind and the disk usage of the database. Nothing is changed,
and the relay may be running.

  --config <file>       configuration file (TOML); defaults are used without it
  --help                print this help

exit status: 0 on success, 1 on failure, 2 for wrong arguments or configuration
";

pub fn run(args: &mut Arguments) -> Result<Finding, CommandError> {
    let config = parse_config_only(args)?;
    let store = open_read_only(&config)?;
    print(&report(&store.stats()?, &store.kind_counts()?))?;
    Ok(Finding::NoProblem)
}

fn report(stats: &Stats, kind_counts: &BTreeMap<u16, u64>) -> String {
    let unused = stats.file_bytes.saturating_sub(stats.used_bytes);
    let mut text = String::new();
    for (name, value) in [
        ("events", stats.events),
        ("events waiting for removal", stats.removing),
        ("deletion marks", stats.deletion_marks),
        ("vanish marks", stats.vanish_marks),
        ("public keys whose events are being erased", stats.vanishing),
        ("marks of erased gift wraps", stats.vanished_wraps),
        (
            "banned public keys whose events are being erased",
            stats.erasing_banned,
        ),
        ("file bytes", stats.file_bytes),
        ("used bytes", stats.used_bytes),
        ("unused bytes in the file", unused),
        (
            "bytes at which new events are refused",
            stats.save_limit_bytes,
        ),
        ("largest file bytes allowed", stats.map_size),
    ] {
        let _ = writeln!(text, "{name}: {value}");
    }
    for (kind, count) in kind_counts {
        let _ = writeln!(text, "events of kind {kind}: {count}");
    }
    for table in &stats.databases {
        let (name, entries, bytes) = (table.name, table.entries, table.bytes);
        let _ = writeln!(text, "table {name}: {entries} entries, {bytes} bytes");
    }
    text
}
