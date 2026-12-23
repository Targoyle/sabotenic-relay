use std::ops::{ControlFlow, Range};

use crate::{
    Id,
    error::MessageError,
    frame::{Edge, FrameLimit, FrameWriter},
    items::ItemSet,
    reader::{Payload, RangeReader},
};

pub(crate) enum ListAnswer {
    Skip,
    OwnList,
}

pub(crate) fn answer(
    items: &ItemSet,
    limit: FrameLimit,
    mut ranges: RangeReader<'_>,
    mut on_id_list: impl FnMut(&[Id], Range<usize>) -> ListAnswer,
) -> Result<Vec<u8>, MessageError> {
    let mut writer = FrameWriter::new(items, limit);
    while let Some(range) = ranges.next_range()? {
        let start = writer.processed_items();
        let end = Edge {
            index: items.first_not_below(range.upper, start),
            bound: range.upper,
        };
        let own = start..end.index;
        let flow = match range.payload {
            Payload::Fingerprint(theirs) if *theirs != items.fingerprint(own.clone()) => {
                writer.split_to(end)
            }
            Payload::IdList(theirs) if matches!(on_id_list(theirs, own), ListAnswer::OwnList) => {
                writer.list_to(end)
            }
            Payload::Skip | Payload::Fingerprint(_) | Payload::IdList(_) => {
                writer.skip_to(end);
                ControlFlow::Continue(())
            }
        };
        if flow.is_break() {
            return Ok(writer.close_with_rest());
        }
    }
    Ok(writer.finish())
}
