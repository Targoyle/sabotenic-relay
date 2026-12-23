use crate::error::DatabaseError;
use crate::fields::{Field, Section, Work};
use crate::tree::RecordSize;

const MARKER: &[u8] = b"\xab\xcd\xefMaxMind.com";
const MAX_METADATA_BYTES: usize = 128 * 1024;
const MAX_STEPS: u32 = 1 << 16;
const SUPPORTED_FORMAT: u64 = 2;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IpVersion {
    V4,
    V6,
}

#[derive(Debug, Clone, Copy)]
pub struct Metadata {
    pub node_count: u32,
    pub record_size: RecordSize,
    pub ip_version: IpVersion,
    pub build_epoch: u64,
}

struct Wanted {
    name: &'static str,
    value: Option<u64>,
}

impl Wanted {
    fn named(name: &'static str) -> Self {
        Self { name, value: None }
    }

    fn found(&self) -> Result<u64, DatabaseError> {
        self.value.ok_or(DatabaseError::MetadataValue(self.name))
    }
}

impl Metadata {
    pub fn split_from(database: &[u8]) -> Result<(&[u8], Self), DatabaseError> {
        let tail_start = database.len().saturating_sub(MAX_METADATA_BYTES);
        let (before, metadata) = database
            .get(tail_start..)
            .and_then(|tail| {
                let marker_in_tail = tail
                    .windows(MARKER.len())
                    .rposition(|window| window == MARKER)?;
                database.split_at_checked(tail_start + marker_in_tail)
            })
            .and_then(|(before, marked)| Some((before, marked.strip_prefix(MARKER)?)))
            .ok_or(DatabaseError::MissingMetadata)?;
        Ok((before, Self::parse(Section::new(metadata))?))
    }

    fn parse(section: Section<'_>) -> Result<Self, DatabaseError> {
        let mut wanted = [
            Wanted::named("binary_format_major_version"),
            Wanted::named("node_count"),
            Wanted::named("record_size"),
            Wanted::named("ip_version"),
            Wanted::named("build_epoch"),
        ];
        let mut work = Work::at_most(MAX_STEPS);
        let (Field::Map { pairs }, mut at) = section.resolve(0, &mut work)? else {
            return Err(DatabaseError::MissingMetadata);
        };
        for _ in 0..pairs {
            let (key, value_at) = section.key(at, &mut work)?;
            if let Some(wanted) = wanted.iter_mut().find(|w| w.name.as_bytes() == key) {
                let (value, _) = section.resolve(value_at, &mut work)?;
                let (Field::Unsigned(value), None) = (value, wanted.value) else {
                    return Err(DatabaseError::MetadataValue(wanted.name));
                };
                wanted.value = Some(value);
            }
            at = section.skip(value_at, &mut work)?;
        }

        let [format, node_count, record_size, ip_version, build_epoch] = &wanted;
        let format = format.found()?;
        if format != SUPPORTED_FORMAT {
            return Err(DatabaseError::FormatVersion(format));
        }
        let record_bits = record_size.found()?;
        Ok(Self {
            node_count: u32::try_from(node_count.found()?)
                .map_err(|_| DatabaseError::MetadataValue(node_count.name))?,
            record_size: RecordSize::from_bits(record_bits)
                .ok_or(DatabaseError::RecordSize(record_bits))?,
            ip_version: match ip_version.found()? {
                4 => IpVersion::V4,
                6 => IpVersion::V6,
                other => return Err(DatabaseError::IpVersion(other)),
            },
            build_epoch: build_epoch.found()?,
        })
    }
}
