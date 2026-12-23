use std::ops::{ControlFlow, Range};

use crate::{
    Id, PROTOCOL_VERSION,
    error::MessageError,
    exchange::{ListAnswer, answer},
    frame::{Edge, FrameLimit, FrameWriter},
    items::ItemSet,
    point::Point,
    reader::Message,
};

#[derive(Clone, Copy, Debug)]
pub struct Client<'a> {
    items: &'a ItemSet,
    limit: FrameLimit,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Reconciliation {
    pub have: Vec<Id>,
    pub need: Vec<Id>,
    pub next_message: Option<Vec<u8>>,
}

impl<'a> Client<'a> {
    pub fn new(items: &'a ItemSet, limit: FrameLimit) -> Self {
        Self { items, limit }
    }

    pub fn initiate(&self) -> Vec<u8> {
        let mut writer = FrameWriter::new(self.items, self.limit);
        let end = Edge {
            index: self.items.len(),
            bound: Point::INFINITY,
        };
        match writer.split_to(end) {
            ControlFlow::Continue(()) => writer.finish(),
            ControlFlow::Break(()) => writer.close_with_rest(),
        }
    }

    pub fn reconcile(&self, message: &[u8]) -> Result<Reconciliation, MessageError> {
        let ranges = match Message::open(message)? {
            Message::Supported(ranges) => ranges,
            Message::OtherVersion(version) => {
                return Err(MessageError::UnsupportedVersion(version));
            }
        };
        let mut found = Reconciliation::default();
        let next_message = answer(self.items, self.limit, ranges, |theirs, own| {
            self.compare(theirs, own, &mut found);
            ListAnswer::Skip
        })?;
        found.next_message = (next_message != [PROTOCOL_VERSION]).then_some(next_message);
        Ok(found)
    }

    fn compare(&self, theirs: &[Id], own: Range<usize>, found: &mut Reconciliation) {
        let mut theirs: Vec<(&Id, bool)> = theirs.iter().map(|id| (id, false)).collect();
        theirs.sort_unstable();
        theirs.dedup();
        for id in self.items.ids(own) {
            let position = theirs.binary_search_by_key(&id, |(id, _)| *id);
            match position.ok().and_then(|index| theirs.get_mut(index)) {
                Some((_, is_shared)) => *is_shared = true,
                None => found.have.push(*id),
            }
        }
        let missing = theirs.iter().filter(|(_, is_shared)| !is_shared);
        found.need.extend(missing.map(|(id, _)| **id));
    }
}
