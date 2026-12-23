use std::ops::Range;

pub const SEGMENTS_PER_MERGE: usize = 8;
const GROWTH_PER_TIER: u64 = 8;
const MOST_MERGED_BYTES: u64 = 1024 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Piece {
    pub serials: Range<u64>,
    pub bytes: u64,
}

fn tier(bytes: u64, smallest_tier_bytes: u64) -> u32 {
    let mut tier = 0;
    let mut most = smallest_tier_bytes.max(1);
    while bytes > most {
        most = most.saturating_mul(GROWTH_PER_TIER);
        tier += 1;
    }
    tier
}

pub fn choose_merge(oldest_first: &[Piece], smallest_tier_bytes: u64) -> Option<Range<usize>> {
    let tiers: Vec<u32> = oldest_first
        .iter()
        .map(|piece| tier(piece.bytes, smallest_tier_bytes))
        .collect();
    let highest = tiers.iter().copied().max()?;
    (0..=highest).find_map(|tier| choose_in_tier(oldest_first, &tiers, tier))
}

fn choose_in_tier(oldest_first: &[Piece], tiers: &[u32], tier: u32) -> Option<Range<usize>> {
    let mut first = 0;
    let mut found = 0;
    let mut bytes: u64 = 0;
    let mut end_before = None;
    for (at, (piece, piece_tier)) in oldest_first.iter().zip(tiers).enumerate() {
        if end_before != Some(piece.serials.start) || *piece_tier > tier {
            found = 0;
        }
        end_before = Some(piece.serials.end);
        if *piece_tier == tier {
            if found == 0 {
                first = at;
                bytes = 0;
            }
            found += 1;
        }
        bytes = bytes.saturating_add(piece.bytes);
        if found == SEGMENTS_PER_MERGE {
            if bytes <= MOST_MERGED_BYTES {
                return Some(first..at + 1);
            }
            found = 0;
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIB: u64 = 1024 * 1024;

    fn in_a_row(sizes: impl IntoIterator<Item = u64>) -> Vec<Piece> {
        sizes
            .into_iter()
            .zip(0..)
            .map(|(bytes, n)| Piece {
                serials: n * 10..(n + 1) * 10,
                bytes,
            })
            .collect()
    }

    #[test]
    fn 同規模のセグメントが規定数連続したらマージする() {
        assert_eq!(choose_merge(&[], MIB), None);
        assert_eq!(choose_merge(&in_a_row([MIB; 7]), MIB), None);
        assert_eq!(choose_merge(&in_a_row([MIB; 8]), MIB), Some(0..8));
        assert_eq!(choose_merge(&in_a_row([0; 9]), MIB), Some(0..8));
        let after_large = [[9 * MIB; 1].as_slice(), &[MIB; 8]].concat();
        assert_eq!(choose_merge(&in_a_row(after_large), MIB), Some(1..9));
    }

    #[test]
    fn 小さいセグメントが挟まっても大きいセグメントが規定数に達すれば一緒にマージする() {
        let sizes = [5 * MIB, 1, 5 * MIB, 5 * MIB, 5 * MIB, 1, 1];
        let sizes = [&sizes[..], &[5 * MIB; 3]].concat();
        assert_eq!(choose_merge(&in_a_row(sizes.clone()), MIB), None);
        let sizes = [&[1][..], &sizes, &[5 * MIB, 1]].concat();
        assert_eq!(choose_merge(&in_a_row(sizes), MIB), Some(1..12));
    }

    #[test]
    fn シリアル番号範囲に隙間があればまたいでマージしない() {
        let mut pieces = in_a_row([MIB; 12]);
        pieces.remove(5);
        assert_eq!(choose_merge(&pieces, MIB), None);
        let mut pieces = in_a_row([MIB; 12]);
        pieces.remove(3);
        assert_eq!(choose_merge(&pieces, MIB), Some(3..11));
    }

    #[test]
    fn マージ後のサイズが上限超過となる組は選ばない() {
        assert_eq!(choose_merge(&in_a_row([128 * MIB; 8]), MIB), Some(0..8));
        assert_eq!(choose_merge(&in_a_row([129 * MIB; 30]), MIB), None);
        assert_eq!(choose_merge(&in_a_row([u64::MAX; 30]), 0), None);
    }

    #[test]
    fn 書き出しを続けてもセグメント数と書き換え量は対数的に増える() {
        let flushed = 1000;
        let mut pieces: Vec<Piece> = Vec::new();
        let mut rewritten = 0;
        let mut most_pieces = 0;
        for piece in in_a_row(vec![5 * MIB; flushed]) {
            pieces.push(piece);
            while let Some(group) = choose_merge(&pieces, 16 * MIB) {
                let merged: Vec<Piece> = pieces.drain(group.clone()).collect();
                let bytes: u64 = merged.iter().map(|piece| piece.bytes).sum();
                rewritten += bytes;
                let serials = merged[0].serials.start..merged[merged.len() - 1].serials.end;
                pieces.insert(group.start, Piece { serials, bytes });
            }
            most_pieces = most_pieces.max(pieces.len());
        }
        assert_eq!(
            pieces.iter().map(|piece| piece.bytes).sum::<u64>(),
            5000 * MIB
        );
        assert!(most_pieces <= 30, "{most_pieces}");
        assert!(rewritten <= 3 * 5000 * MIB, "{}", rewritten / MIB);
    }
}
