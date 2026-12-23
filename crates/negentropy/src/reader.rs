use crate::{
    ID_LEN, Id, PROTOCOL_VERSION,
    error::MessageError,
    fingerprint::Fingerprint,
    frame::{MODE_FINGERPRINT, MODE_ID_LIST, MODE_SKIP},
    point::Point,
    varint::take_varint,
};

const FIRST_VERSION: u8 = 0x60;
const LAST_VERSION: u8 = 0x6f;

pub(crate) enum Message<'a> {
    Supported(RangeReader<'a>),
    OtherVersion(u8),
}

impl<'a> Message<'a> {
    pub fn open(message: &'a [u8]) -> Result<Self, MessageError> {
        match message.split_first() {
            None => Err(MessageError::Empty),
            Some((&PROTOCOL_VERSION, ranges)) => Ok(Self::Supported(RangeReader {
                rest: ranges,
                lower: Point::START,
            })),
            Some((&version @ FIRST_VERSION..=LAST_VERSION, _)) => Ok(Self::OtherVersion(version)),
            Some((&byte, _)) => Err(MessageError::NotAVersion(byte)),
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct ReceivedRange<'a> {
    pub upper: Point,
    pub payload: Payload<'a>,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Payload<'a> {
    Skip,
    Fingerprint(&'a Fingerprint),
    IdList(&'a [Id]),
}

pub(crate) struct RangeReader<'a> {
    rest: &'a [u8],
    lower: Point,
}

impl<'a> RangeReader<'a> {
    pub fn next_range(&mut self) -> Result<Option<ReceivedRange<'a>>, MessageError> {
        if self.rest.is_empty() {
            return Ok(None);
        }
        if self.lower == Point::INFINITY {
            return Err(MessageError::RangeAfterInfinity);
        }
        let upper = self.bound()?;
        if upper < self.lower {
            return Err(MessageError::RangeReversed);
        }
        self.lower = upper;
        let payload = match take_varint(&mut self.rest)? {
            MODE_SKIP => Payload::Skip,
            MODE_FINGERPRINT => Payload::Fingerprint(self.fingerprint()?),
            MODE_ID_LIST => Payload::IdList(self.id_list()?),
            mode => return Err(MessageError::UnknownMode(mode)),
        };
        Ok(Some(ReceivedRange { upper, payload }))
    }

    fn bound(&mut self) -> Result<Point, MessageError> {
        let encoded_timestamp = take_varint(&mut self.rest)?;
        let prefix_len = take_varint(&mut self.rest)?;
        let prefix = usize::try_from(prefix_len)
            .ok()
            .filter(|len| *len <= ID_LEN)
            .ok_or(MessageError::IdPrefixTooLong(prefix_len))
            .and_then(|len| self.take(len, "an ID prefix"))?;
        let Some(offset) = encoded_timestamp.checked_sub(1) else {
            return Ok(Point::INFINITY);
        };
        let mut bound = (self.lower.created_at.checked_add(offset))
            .map(Point::at)
            .filter(|bound| *bound != Point::INFINITY)
            .ok_or(MessageError::TimestampOutOfRange)?;
        for (kept, byte) in bound.id.iter_mut().zip(prefix) {
            *kept = *byte;
        }
        Ok(bound)
    }

    fn fingerprint(&mut self) -> Result<&'a Fingerprint, MessageError> {
        let (fingerprint, rest) =
            (self.rest.split_first_chunk()).ok_or(MessageError::Truncated("a fingerprint"))?;
        self.rest = rest;
        Ok(fingerprint)
    }

    fn id_list(&mut self) -> Result<&'a [Id], MessageError> {
        let declared = take_varint(&mut self.rest)?;
        let available = self.rest.len();
        let bytes = usize::try_from(declared)
            .ok()
            .and_then(|count| count.checked_mul(ID_LEN))
            .and_then(|len| self.rest.split_off(..len))
            .ok_or(MessageError::IdListTooLong {
                declared,
                available,
            })?;
        let (ids, _) = bytes.as_chunks();
        Ok(ids)
    }

    fn take(&mut self, len: usize, part: &'static str) -> Result<&'a [u8], MessageError> {
        self.rest
            .split_off(..len)
            .ok_or(MessageError::Truncated(part))
    }
}
