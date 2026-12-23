use crate::{ID_LEN, Id};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Point {
    pub created_at: u64,
    pub id: Id,
}

impl Point {
    pub const START: Self = Self::at(0);
    pub const INFINITY: Self = Self::at(u64::MAX);

    pub const fn at(created_at: u64) -> Self {
        Self {
            created_at,
            id: [0; ID_LEN],
        }
    }

    pub fn shortest_between(last: Self, next: Self) -> Self {
        let mut bound = Self::at(next.created_at);
        if last.created_at == next.created_at {
            for ((kept, byte), last_byte) in bound.id.iter_mut().zip(next.id).zip(last.id) {
                *kept = byte;
                if byte != last_byte {
                    break;
                }
            }
        }
        bound
    }

    pub fn id_without_trailing_zeros(&self) -> &[u8] {
        let len = (self.id.iter().rposition(|byte| *byte != 0)).map_or(0, |last| last + 1);
        self.id.get(..len).unwrap_or_default()
    }
}
