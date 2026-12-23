use crate::error::DatabaseError;

pub const SEPARATOR_BYTES: usize = 16;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecordSize {
    Bits24,
    Bits28,
    Bits32,
}

impl RecordSize {
    pub fn from_bits(bits: u64) -> Option<Self> {
        match bits {
            24 => Some(Self::Bits24),
            28 => Some(Self::Bits28),
            32 => Some(Self::Bits32),
            _ => None,
        }
    }

    pub fn node_bytes(self) -> usize {
        match self {
            Self::Bits24 => 6,
            Self::Bits28 => 7,
            Self::Bits32 => 8,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Destination {
    Node(u32),
    Nothing,
    Data(usize),
}

#[derive(Debug, Clone, Copy)]
pub struct Tree<'a> {
    pub nodes: &'a [u8],
    pub node_count: u32,
    pub record_size: RecordSize,
    pub data_len: usize,
}

impl Tree<'_> {
    pub fn root(&self) -> Result<Destination, DatabaseError> {
        self.destination(0)
    }

    pub fn walk(
        &self,
        from: Destination,
        address: u128,
        bits: u32,
    ) -> Result<Destination, DatabaseError> {
        let mut here = from;
        for bits_after_this in (0..bits).rev() {
            let Destination::Node(node) = here else {
                break;
            };
            here = self.child(node, (address >> bits_after_this) & 1 == 1)?;
        }
        Ok(here)
    }

    pub fn child(&self, node: u32, is_right: bool) -> Result<Destination, DatabaseError> {
        self.destination(self.record(node, is_right)?)
    }

    fn record(&self, node: u32, is_right: bool) -> Result<u32, DatabaseError> {
        let node_bytes = self.record_size.node_bytes();
        let node = usize::try_from(node)
            .ok()
            .and_then(|node| node.checked_mul(node_bytes))
            .and_then(|start| self.nodes.get(start..)?.get(..node_bytes))
            .ok_or(DatabaseError::TreeTooShort)?;
        let record = match (node, is_right) {
            (&[a, b, c, _, _, _], false) => [0, a, b, c],
            (&[_, _, _, a, b, c], true) => [0, a, b, c],
            (&[a, b, c, high, _, _, _], false) => [high >> 4, a, b, c],
            (&[_, _, _, high, a, b, c], true) => [high & 0xf, a, b, c],
            (&[a, b, c, d, _, _, _, _], false) => [a, b, c, d],
            (&[_, _, _, _, a, b, c, d], true) => [a, b, c, d],
            _ => return Err(DatabaseError::TreeTooShort),
        };
        Ok(u32::from_be_bytes(record))
    }

    fn destination(&self, record: u32) -> Result<Destination, DatabaseError> {
        let Some(after_nodes) = record.checked_sub(self.node_count) else {
            return Ok(Destination::Node(record));
        };
        if after_nodes == 0 {
            return Ok(Destination::Nothing);
        }
        usize::try_from(after_nodes)
            .ok()
            .and_then(|after_nodes| after_nodes.checked_sub(SEPARATOR_BYTES))
            .filter(|offset| *offset < self.data_len)
            .map(Destination::Data)
            .ok_or(DatabaseError::RecordOutOfRange)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 仕様のとおりに_3_通りの大きさのノードを読む() {
        for (record_size, nodes, records) in [
            (
                RecordSize::Bits24,
                &[0x12, 0x34, 0x56, 0x78, 0x9a, 0xbc][..],
                [0x0012_3456, 0x0078_9abc],
            ),
            (
                RecordSize::Bits28,
                &[0x12, 0x34, 0x56, 0xef, 0x78, 0x9a, 0xbc],
                [0x0e12_3456, 0x0f78_9abc],
            ),
            (
                RecordSize::Bits32,
                &[0xfe, 0x12, 0x34, 0x56, 0xdc, 0x78, 0x9a, 0xbc],
                [0xfe12_3456, 0xdc78_9abc],
            ),
        ] {
            let tree = Tree {
                nodes,
                node_count: 1,
                record_size,
                data_len: 0,
            };
            assert_eq!(nodes.len(), record_size.node_bytes());
            assert_eq!(tree.record(0, false), Ok(records[0]));
            assert_eq!(tree.record(0, true), Ok(records[1]));
            for missing in [1, u32::MAX] {
                assert_eq!(
                    tree.record(missing, false),
                    Err(DatabaseError::TreeTooShort)
                );
            }
        }
    }

    #[test]
    fn 仕様の例のとおりに_レコードの値の意味を決める() {
        let tree = Tree {
            nodes: &[],
            node_count: 1000,
            record_size: RecordSize::Bits24,
            data_len: 4985,
        };
        assert_eq!(tree.destination(999), Ok(Destination::Node(999)));
        assert_eq!(tree.destination(1000), Ok(Destination::Nothing));
        for between in [1001, 1015] {
            assert_eq!(
                tree.destination(between),
                Err(DatabaseError::RecordOutOfRange)
            );
        }
        assert_eq!(tree.destination(1016), Ok(Destination::Data(0)));
        assert_eq!(tree.destination(6000), Ok(Destination::Data(4984)));
        for outside in [6001, u32::MAX] {
            assert_eq!(
                tree.destination(outside),
                Err(DatabaseError::RecordOutOfRange)
            );
        }
    }
}
