use crate::error::DatabaseError;

const POINTER: u8 = 1;
const TEXT: u8 = 2;
const DOUBLE: u8 = 3;
const BYTES: u8 = 4;
const UINT16: u8 = 5;
const UINT32: u8 = 6;
const MAP: u8 = 7;
const INT32: u8 = 8;
const UINT64: u8 = 9;
const UINT128: u8 = 10;
const ARRAY: u8 = 11;
const BOOLEAN: u8 = 14;
const FLOAT: u8 = 15;
const BEFORE_EXTENDED_TYPES: u8 = 7;

#[derive(Debug)]
pub struct Work {
    steps_left: u32,
}

impl Work {
    pub fn at_most(steps: u32) -> Self {
        Self { steps_left: steps }
    }

    fn step(&mut self) -> Result<(), DatabaseError> {
        self.steps_left = self
            .steps_left
            .checked_sub(1)
            .ok_or(DatabaseError::TooMuchWork)?;
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Field<'a> {
    Pointer(usize),
    Text(&'a [u8]),
    Unsigned(u64),
    Map { pairs: usize },
    Array { items: usize },
    Other,
}

#[derive(Debug, Clone, Copy)]
pub struct Section<'a> {
    bytes: &'a [u8],
}

struct Cursor<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl<'a> Cursor<'a> {
    fn take(&mut self, len: usize) -> Result<&'a [u8], DatabaseError> {
        let taken = self
            .at
            .checked_add(len)
            .and_then(|end| self.bytes.get(self.at..end))
            .ok_or(DatabaseError::FieldOutOfRange)?;
        self.at += len;
        Ok(taken)
    }

    fn byte(&mut self) -> Result<u8, DatabaseError> {
        match self.take(1)? {
            &[byte] => Ok(byte),
            _ => Err(DatabaseError::FieldOutOfRange),
        }
    }

    fn position(&mut self, len: usize, high_bits: u8) -> Result<usize, DatabaseError> {
        let value = big_endian(u64::from(high_bits), self.take(len)?);
        usize::try_from(value).map_err(|_| DatabaseError::FieldOutOfRange)
    }

    fn unsigned(&mut self, len: usize, max_len: usize) -> Result<Field<'a>, DatabaseError> {
        if len > max_len {
            return Err(DatabaseError::MalformedField);
        }
        Ok(Field::Unsigned(big_endian(0, self.take(len)?)))
    }

    fn pointer(&mut self, control: u8) -> Result<Field<'a>, DatabaseError> {
        let high_bits = control & 0b111;
        let (target, offset) = match (control >> 3) & 0b11 {
            0 => (self.position(1, high_bits)?, 0),
            1 => (self.position(2, high_bits)?, 2048),
            2 => (self.position(3, high_bits)?, 526_336),
            _ => (self.position(4, 0)?, 0),
        };
        target
            .checked_add(offset)
            .map(Field::Pointer)
            .ok_or(DatabaseError::FieldOutOfRange)
    }

    fn size(&mut self, control: u8) -> Result<usize, DatabaseError> {
        Ok(match control & 0b1_1111 {
            29 => 29 + self.position(1, 0)?,
            30 => 285 + self.position(2, 0)?,
            31 => 65_821 + self.position(3, 0)?,
            size => usize::from(size),
        })
    }

    fn field(&mut self) -> Result<Field<'a>, DatabaseError> {
        let control = self.byte()?;
        let kind = match control >> 5 {
            POINTER => return self.pointer(control),
            0 => self
                .byte()?
                .checked_add(BEFORE_EXTENDED_TYPES)
                .filter(|kind| *kind > BEFORE_EXTENDED_TYPES)
                .ok_or(DatabaseError::MalformedField)?,
            kind => kind,
        };
        let size = self.size(control)?;
        match (kind, size) {
            (TEXT, _) => self.take(size).map(Field::Text),
            (UINT16, _) => self.unsigned(size, 2),
            (UINT32, _) => self.unsigned(size, 4),
            (UINT64, _) => self.unsigned(size, 8),
            (MAP, pairs) => Ok(Field::Map { pairs }),
            (ARRAY, items) => Ok(Field::Array { items }),
            (BOOLEAN, 0 | 1) => Ok(Field::Other),
            (BYTES, _) | (DOUBLE, 8) | (FLOAT, 4) | (INT32, 0..=4) | (UINT128, 0..=16) => {
                self.take(size).map(|_| Field::Other)
            }
            _ => Err(DatabaseError::MalformedField),
        }
    }
}

fn big_endian(high_bits: u64, bytes: &[u8]) -> u64 {
    bytes
        .iter()
        .fold(high_bits, |value, byte| (value << 8) | u64::from(*byte))
}

impl<'a> Section<'a> {
    pub fn new(bytes: &'a [u8]) -> Self {
        Self { bytes }
    }

    pub fn read(self, at: usize, work: &mut Work) -> Result<(Field<'a>, usize), DatabaseError> {
        work.step()?;
        let mut cursor = Cursor {
            bytes: self.bytes,
            at,
        };
        let field = cursor.field()?;
        Ok((field, cursor.at))
    }

    pub fn resolve(self, at: usize, work: &mut Work) -> Result<(Field<'a>, usize), DatabaseError> {
        let found = self.read(at, work)?;
        let (Field::Pointer(target), _) = found else {
            return Ok(found);
        };
        match self.read(target, work)? {
            (Field::Pointer(_), _) => Err(DatabaseError::PointerToPointer),
            resolved => Ok(resolved),
        }
    }

    pub fn key(self, at: usize, work: &mut Work) -> Result<(&'a [u8], usize), DatabaseError> {
        let (key, after_key) = self.read(at, work)?;
        let key = match key {
            Field::Pointer(target) => self.read(target, work)?.0,
            key => key,
        };
        match key {
            Field::Text(name) => Ok((name, after_key)),
            _ => Err(DatabaseError::MalformedField),
        }
    }

    pub fn skip(self, at: usize, work: &mut Work) -> Result<usize, DatabaseError> {
        let mut at = at;
        let mut fields_left: usize = 1;
        while fields_left > 0 {
            let (field, after_field) = self.read(at, work)?;
            let inside = match field {
                Field::Map { pairs } => pairs.saturating_mul(2),
                Field::Array { items } => items,
                Field::Pointer(_) | Field::Text(_) | Field::Unsigned(_) | Field::Other => 0,
            };
            fields_left = (fields_left - 1).saturating_add(inside);
            at = after_field;
        }
        Ok(at)
    }

    pub fn find(
        self,
        map_at: usize,
        name: &[u8],
        work: &mut Work,
    ) -> Result<Option<usize>, DatabaseError> {
        let (Field::Map { pairs }, mut at) = self.resolve(map_at, work)? else {
            return Err(DatabaseError::UnexpectedType);
        };
        for _ in 0..pairs {
            let (key, value_at) = self.key(at, work)?;
            if key == name {
                return Ok(Some(value_at));
            }
            at = self.skip(value_at, work)?;
        }
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(bytes: &[u8]) -> Result<(Field<'_>, usize), DatabaseError> {
        Section::new(bytes).read(0, &mut Work::at_most(1))
    }

    fn followed_by(head: &[u8], payload_len: usize) -> Vec<u8> {
        let mut bytes = head.to_vec();
        bytes.resize(head.len() + payload_len, b'x');
        bytes
    }

    #[test]
    fn 仕様の例どおりに項目のサイズを読む() {
        for (head, len) in [
            (&[0b0100_0010][..], 2),
            (&[0b0101_1100], 28),
            (&[0b0101_1101, 51], 80),
            (&[0b0101_1110, 51, 51], 13_392),
            (&[0b0101_1111, 51, 51, 51], 3_421_264),
        ] {
            let bytes = followed_by(head, len);
            let Ok((Field::Text(text), end)) = read(&bytes) else {
                panic!("文字列フィールドを期待した: {head:?}");
            };
            assert_eq!((text.len(), end), (len, bytes.len()));
            assert_eq!(
                read(&bytes[..bytes.len() - 1]),
                Err(DatabaseError::FieldOutOfRange)
            );
        }
        assert_eq!(read(&[0b1100_0001, 7]), Ok((Field::Unsigned(7), 2)));
        assert_eq!(read(&[0b1010_0000]), Ok((Field::Unsigned(0), 1)));
        assert_eq!(
            read(&[0b0000_0011, 0b0000_0011, 1, 2, 3]),
            Ok((Field::Other, 5))
        );
        assert_eq!(read(&[0b1110_0010]), Ok((Field::Map { pairs: 2 }, 1)));
        assert_eq!(read(&[0b0000_0011, 4]), Ok((Field::Array { items: 3 }, 2)));
        assert_eq!(read(&[0b0000_0001, 7]), Ok((Field::Other, 2)));
        assert_eq!(
            read(&[0b0000_1000, 2, 1, 0, 0, 0, 0, 0, 0, 2]),
            Ok((Field::Unsigned((1 << 56) + 2), 10))
        );
    }

    #[test]
    fn 仕様どおりに_4_通りのサイズのポインターを読む() {
        for (bytes, target) in [
            (&[0b0010_0101, 3][..], 0x503),
            (&[0b0010_1101, 0, 3], 0x5_0003 + 2048),
            (&[0b0011_0101, 0, 0, 3], 0x500_0003 + 526_336),
            (&[0b0011_1101, 0xff, 0, 0, 3], 0xff00_0003),
        ] {
            assert_eq!(read(bytes), Ok((Field::Pointer(target), bytes.len())));
        }
    }

    #[test]
    fn 不正な型とサイズを拒否する() {
        let long = |head: &[u8]| followed_by(head, 40);
        for bytes in [
            long(&[0b0000_0000, 0]),
            long(&[0b0000_0000, 5]),
            long(&[0b0000_0000, 6]),
            long(&[0b0000_0000, 9]),
            long(&[0b0000_0000, 255]),
            long(&[0b1010_0011]),
            long(&[0b1100_0101]),
            long(&[0b0000_1001, 2]),
            long(&[0b0110_0111]),
            long(&[0b0000_0101, 1]),
            long(&[0b0001_0001, 3]),
            long(&[0b0000_0010, 7]),
            long(&[0b0000_0011, 8]),
        ] {
            assert_eq!(
                read(&bytes),
                Err(DatabaseError::MalformedField),
                "{bytes:?}"
            );
        }
        for bytes in [
            &[][..],
            &[0b0000_0000],
            &[0b0101_1101],
            &[0b0011_1000, 0, 0],
        ] {
            assert_eq!(
                read(bytes),
                Err(DatabaseError::FieldOutOfRange),
                "{bytes:?}"
            );
        }
        let far = Section::new(&[0; 4]).read(usize::MAX, &mut Work::at_most(1));
        assert_eq!(far, Err(DatabaseError::FieldOutOfRange));
    }

    #[test]
    fn 入れ子の値をポインターをたどらずにスキップする() {
        let pointer_to_itself = [0b0010_0000, 0];
        let nested = [
            0b1110_0010,
            0b0100_0001,
            b'a',
            0b0000_0010,
            4,
            0b1010_0001,
            9,
            0b1110_0001,
            0b0100_0001,
            b'c',
            0b0000_0001,
            7,
            0b0100_0001,
            b'b',
            0b0010_0000,
            0,
        ];
        for bytes in [&pointer_to_itself[..], &nested] {
            let section = Section::new(bytes);
            assert_eq!(section.skip(0, &mut Work::at_most(20)), Ok(bytes.len()));
        }
    }

    #[test]
    fn ポインターがポインターを指す場合を拒否する() {
        let section = Section::new(&[0b0010_0000, 0]);
        let mut work = Work::at_most(100);
        assert_eq!(
            section.resolve(0, &mut work),
            Err(DatabaseError::PointerToPointer)
        );
        assert_eq!(
            section.find(0, b"country", &mut work),
            Err(DatabaseError::PointerToPointer)
        );
        let map_with_that_key = Section::new(&[0b1110_0001, 0b0010_0000, 1]);
        assert_eq!(
            map_with_that_key.find(0, b"country", &mut work),
            Err(DatabaseError::MalformedField)
        );
    }

    #[test]
    fn 宣言された要素数が過大な値は処理コスト上限かデータ終端で停止する() {
        let endless_maps = vec![0b1111_1111; 1 << 20];
        assert_eq!(
            Section::new(&endless_maps).skip(0, &mut Work::at_most(1000)),
            Err(DatabaseError::TooMuchWork)
        );
        assert_eq!(
            Section::new(&endless_maps[..100]).skip(0, &mut Work::at_most(1000)),
            Err(DatabaseError::FieldOutOfRange)
        );
    }
}
