use crate::error::MessageError;

pub(crate) const VARINT_MAX_LEN: usize = 10;

const CONTINUES: u8 = 0x80;
const DIGIT_BITS: u32 = 7;

pub(crate) fn varint(value: u64) -> impl Iterator<Item = u8> {
    let last_digit = value.checked_ilog2().map_or(0, |top| top / DIGIT_BITS);
    (0..=last_digit).rev().map(move |digit| {
        let bits = (value >> (digit * DIGIT_BITS)) as u8 & !CONTINUES;
        if digit == 0 { bits } else { bits | CONTINUES }
    })
}

pub(crate) fn take_varint(rest: &mut &[u8]) -> Result<u64, MessageError> {
    if rest.first() == Some(&CONTINUES) {
        return Err(MessageError::VarintNotMinimal);
    }
    let mut value = 0u64;
    loop {
        let byte = *rest
            .split_off_first()
            .ok_or(MessageError::Truncated("a varint"))?;
        value = value
            .checked_mul(1 << DIGIT_BITS)
            .ok_or(MessageError::VarintTooLarge)?
            | u64::from(byte & !CONTINUES);
        if byte & CONTINUES == 0 {
            return Ok(value);
        }
    }
}
