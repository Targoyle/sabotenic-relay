use sabotenic_proto::{Event, EventView};

use crate::store::BYTES_PER_UNIT;
use crate::write::deletion_targets;

const FIXED_ENTRIES: usize = 6;
const BYTES_PER_ENTRY: usize = 80;
const RECORD_HEADER_BYTES: usize = 108;
const TAG_HEADER_BYTES: usize = 6;
const LARGEST_RECORD_IN_SHARED_PAGE: usize = 2022;
const PAGE_HEADER_BYTES: usize = 16;

pub fn stored_bytes(ev: &Event, json: &[u8]) -> usize {
    let mut entries = FIXED_ENTRIES + deletion_targets(ev);
    let mut record = RECORD_HEADER_BYTES.saturating_add(json.len());
    for (_, value) in ev.indexed_tags() {
        entries += 1;
        record = record.saturating_add(TAG_HEADER_BYTES + value.len());
    }
    if record > LARGEST_RECORD_IN_SHARED_PAGE {
        record = record
            .saturating_add(PAGE_HEADER_BYTES)
            .div_ceil(BYTES_PER_UNIT)
            .saturating_mul(BYTES_PER_UNIT);
    }
    record.saturating_add(entries.saturating_mul(BYTES_PER_ENTRY))
}
