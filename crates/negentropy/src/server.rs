use crate::{
    PROTOCOL_VERSION,
    error::MessageError,
    exchange::{ListAnswer, answer},
    frame::FrameLimit,
    items::ItemSet,
    reader::Message,
};

#[derive(Clone, Copy, Debug)]
pub struct Server<'a> {
    items: &'a ItemSet,
    limit: FrameLimit,
}

impl<'a> Server<'a> {
    pub fn new(items: &'a ItemSet, limit: FrameLimit) -> Self {
        Self { items, limit }
    }

    pub fn respond(&self, message: &[u8]) -> Result<Vec<u8>, MessageError> {
        let ranges = match Message::open(message)? {
            Message::Supported(ranges) => ranges,
            Message::OtherVersion(_) => return Ok(vec![PROTOCOL_VERSION]),
        };
        answer(self.items, self.limit, ranges, |theirs, own| {
            if theirs.len() == own.len() && theirs.iter().eq(self.items.ids(own)) {
                ListAnswer::Skip
            } else {
                ListAnswer::OwnList
            }
        })
    }
}
