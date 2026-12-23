use std::cmp::Reverse;

use proptest::{collection::vec, prelude::*, sample::Index};

use crate::{
    AddError, Client, FrameLimit, Id, ItemSet, ItemSetBuilder, MessageError, PROTOCOL_VERSION,
    Server,
    cost::{Cost, cost_of},
    fingerprint::{Fingerprint, IdSum},
    frame::{BUCKETS, MODE_FINGERPRINT, MODE_ID_LIST, MODE_SKIP},
    items::SUM_INTERVAL,
    point::Point,
    reader::{Message, Payload, RangeReader, ReceivedRange},
    varint::{VARINT_MAX_LEN, take_varint, varint},
};

fn set_of(items: impl IntoIterator<Item = (u64, Id)>) -> ItemSet {
    let mut builder = ItemSetBuilder::new(usize::MAX);
    for (created_at, id) in items {
        builder.add(created_at, id).unwrap();
    }
    builder.build()
}

fn scattered_id(seed: u64) -> Id {
    let mut state = seed;
    let mut id = [0; 32];
    for bytes in id.as_chunks_mut::<8>().0 {
        state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mixed = (state ^ (state >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        *bytes = (mixed ^ (mixed >> 27)).to_le_bytes();
    }
    id
}

fn regular_set(len: u64) -> ItemSet {
    set_of((0..len).map(|n| (1_000_000 + n * 10, scattered_id(n))))
}

fn hex(text: &str) -> Vec<u8> {
    let digits: Vec<u8> = text
        .chars()
        .map(|digit| digit.to_digit(16).unwrap() as u8)
        .collect();
    let (pairs, rest) = digits.as_chunks::<2>();
    assert!(rest.is_empty());
    pairs.iter().map(|[high, low]| high << 4 | low).collect()
}

fn ranges_of(message: &[u8]) -> RangeReader<'_> {
    match Message::open(message).unwrap() {
        Message::Supported(ranges) => ranges,
        Message::OtherVersion(version) => panic!("version {version:#04x}"),
    }
}

fn all_ranges(message: &[u8]) -> Result<Vec<ReceivedRange<'_>>, MessageError> {
    let mut reader = ranges_of(message);
    let mut ranges = Vec::new();
    while let Some(range) = reader.next_range()? {
        ranges.push(range);
    }
    Ok(ranges)
}

fn naive_fingerprint(items: &[Point]) -> Fingerprint {
    let mut sum = IdSum::default();
    items.iter().for_each(|item| sum.add(&item.id));
    sum.fingerprint(items.len())
}

fn crowded_id() -> impl Strategy<Value = Id> {
    let byte = || prop_oneof![Just(0u8), Just(1), Just(0xff)];
    (byte(), byte(), byte(), 0..4u8, 0..32usize).prop_map(|(first, second, third, tail, at)| {
        let mut id = [0; 32];
        id[0] = first;
        id[1] = second;
        id[2] = third;
        id[at] ^= tail;
        id
    })
}

fn timestamp() -> impl Strategy<Value = u64> {
    prop_oneof![
        4 => 0..6u64,
        2 => 1_700_000_000..1_700_000_006u64,
        1 => u64::from(u32::MAX) - 2..u64::from(u32::MAX) + 3,
        1 => u64::MAX - 3..u64::MAX,
    ]
}

fn item() -> impl Strategy<Value = (u64, Id)> {
    (timestamp(), prop_oneof![crowded_id(), any::<Id>()])
}

#[test]
fn varintは上位の桁から並べ最後のバイト以外の最上位ビットを立てる() {
    for (value, expected) in [
        (0, "00"),
        (127, "7f"),
        (128, "8100"),
        (300, "822c"),
        (16_384, "818000"),
        (1_700_000_000, "86aacfe200"),
        (u64::MAX, "81ffffffffffffffff7f"),
    ] {
        assert_eq!(varint(value).collect::<Vec<_>>(), hex(expected));
        assert_eq!(take_varint(&mut hex(expected).as_slice()), Ok(value));
    }
}

#[test]
fn 壊れたvarintを理由ごとに区別して拒否する() {
    for (bytes, expected) in [
        ("", MessageError::Truncated("a varint")),
        ("81", MessageError::Truncated("a varint")),
        ("8001", MessageError::VarintNotMinimal),
        ("80", MessageError::VarintNotMinimal),
        ("82808080808080808000", MessageError::VarintTooLarge),
        ("ffffffffffffffffffffffff", MessageError::VarintTooLarge),
    ] {
        assert_eq!(take_varint(&mut hex(bytes).as_slice()), Err(expected));
    }
}

#[test]
fn フィンガープリントはidの和と個数のsha256の先頭16バイトになる() {
    for (ids, expected) in [
        (vec![], "7f9c9e31ac8256ca2f258583df262dbc"),
        (vec![[1; 32]], "ce041765675ad4d93378e20bd3a7d0d9"),
        (vec![[0xff; 32]; 2], "c66ec0b91041dd7d6987a5478d39fdb0"),
        (vec![[7; 32]; 200], "eedb9247419d8ec836a3d93d2a01059c"),
    ] {
        let mut sum = IdSum::default();
        ids.iter().for_each(|id| sum.add(id));
        assert_eq!(sum.fingerprint(ids.len()).to_vec(), hex(expected));
    }
}

#[test]
fn 境界は時刻が違えばid無しで同じなら共通部分より1バイト長い() {
    let point = |created_at, first: u8, second: u8| {
        let mut id = [9; 32];
        (id[0], id[1]) = (first, second);
        Point { created_at, id }
    };
    let bound = Point::shortest_between(point(5, 1, 1), point(6, 1, 1));
    assert_eq!(bound, Point::at(6));
    assert_eq!(bound.id_without_trailing_zeros(), []);
    let bound = Point::shortest_between(point(5, 1, 1), point(5, 1, 2));
    assert_eq!(bound.id_without_trailing_zeros(), [1, 2]);
    let bound = Point::shortest_between(point(5, 1, 1), point(5, 3, 1));
    assert_eq!(bound.id_without_trailing_zeros(), [3]);
}

#[test]
fn 要素1件のメモリは2106年より前の時刻なら37バイト未満でそれ以降なら41バイト未満になる() {
    let count = 100_000;
    let set = regular_set(count);
    let per_item = set.memory_usage() as f64 / count as f64;
    assert!(per_item <= 36.51, "{per_item}");
    let far = set_of((0..count).map(|n| (u64::from(u32::MAX) + 1 + n, scattered_id(n))));
    let per_item = far.memory_usage() as f64 / count as f64;
    assert!(per_item <= 40.51, "{per_item}");
}

#[test]
fn 集合の構築中に確保する領域は要素数の上限を超えない() {
    let mut builder = ItemSetBuilder::new(100);
    for n in 0..100 {
        builder.add(n, scattered_id(n)).unwrap();
        assert!(builder.memory_usage() <= 36 * 100);
    }
    assert_eq!(
        builder.add(100, scattered_id(100)),
        Err(AddError::Full { max: 100 })
    );
    assert_eq!(builder.build().len(), 100);
}

#[test]
fn 無限大を表す時刻の要素は追加できない() {
    let mut builder = ItemSetBuilder::new(10);
    assert_eq!(
        builder.add(u64::MAX, [1; 32]),
        Err(AddError::ReservedTimestamp(u64::MAX))
    );
    assert!(builder.is_empty());
    assert!(builder.build().is_empty());
}

fn cost_of_response(set: &ItemSet, limit: usize, message: &[u8]) -> Cost {
    let server = Server::new(set, FrameLimit::new(limit).unwrap());
    cost_of(|| {
        server.respond(message).unwrap();
    })
}

fn highest_cost(items: usize, message_len: usize, limit: usize) -> Cost {
    let ranges = message_len / 3 + 1;
    let search = 2 * (items.ilog2() as usize + 1) + 3;
    let fingerprints = message_len / 19 + limit / 19 + 1;
    let ids = message_len / 32 + limit / 32;
    Cost {
        items_read: ranges * search + fingerprints * 2 * SUM_INTERVAL + ids,
        hashes: fingerprints,
    }
}

fn dense_message(ranges: u64, range: impl Fn(u64) -> Vec<u8>) -> Vec<u8> {
    let mut message = vec![PROTOCOL_VERSION];
    message.extend((0..ranges).flat_map(range));
    message
}

#[test]
fn 応答1回の計算量はメッセージと応答の大きさで決まり集合の大きさには対数でしか依存しない() {
    let limit = 4096;
    for items in [1_000, 100_000] {
        let set = regular_set(items);
        let step = items * 10 / 2_000;
        let bound = |n: u64, mode: u64| {
            let offset = if n == 0 { 1_000_000 } else { step };
            let mut range: Vec<u8> = varint(offset + 1).collect();
            range.push(0);
            range.extend(varint(mode));
            range
        };
        let skips = dense_message(2_000, |n| bound(n, MODE_SKIP));
        let different = dense_message(2_000, |n| {
            let mut range = bound(n, MODE_FINGERPRINT);
            range.extend([0; 16]);
            range
        });
        let same = dense_message(2_000, |n| {
            let end = 1_000_000 + n * step;
            let index = |created_at| set.first_not_below(Point::at(created_at), 0);
            let start = if n == 0 { 0 } else { index(end - step) };
            let mut range = bound(n, MODE_FINGERPRINT);
            range.extend(set.fingerprint(start..index(end)));
            range
        });
        let empty_lists = dense_message(2_000, |n| {
            let mut range = bound(n, MODE_ID_LIST);
            range.push(0);
            range
        });
        let everything = hex("6100000200");
        for message in [&skips, &different, &same, &empty_lists, &everything] {
            let cost = cost_of_response(&set, limit, message);
            let highest = highest_cost(items as usize, message.len(), limit);
            assert!(
                cost.items_read <= highest.items_read,
                "{cost:?} {highest:?}"
            );
            assert!(cost.hashes <= highest.hashes, "{cost:?} {highest:?}");
        }
        assert_eq!(cost_of_response(&set, limit, &same).hashes, 2_000);
    }
}

#[test]
fn フレームサイズの上限に達したら残りの範囲の計算をしない() {
    let set = regular_set(100_000);
    let mismatches = dense_message(1_000, |n| {
        let mut range: Vec<u8> = varint(if n == 0 { 1_000_001 } else { 1_001 }).collect();
        range.extend([0, MODE_FINGERPRINT as u8]);
        range.extend([0; 16]);
        range
    });
    let cost = cost_of_response(&set, 1_024, &mismatches);
    let written = 1_024 / 19;
    let compared = written / BUCKETS + 1;
    assert!(cost.hashes <= written + compared, "{cost:?}");
}

proptest! {
    #[test]
    fn varintは往復しバイト数は上限を超えない(value in any::<u64>(), shift in 0..64u32) {
        let value = value >> shift;
        let bytes: Vec<u8> = varint(value).collect();
        prop_assert!(bytes.len() <= VARINT_MAX_LEN);
        let mut rest = bytes.as_slice();
        prop_assert_eq!(take_varint(&mut rest), Ok(value));
        prop_assert!(rest.is_empty());
    }

    #[test]
    fn 集合は時刻とidの順に並び重複を含まない(
        mut items in vec(item(), 0..300),
        order in 0..3,
    ) {
        match order {
            0 => items.sort_unstable(),
            1 => items.sort_unstable_by_key(|item| Reverse(item.0)),
            _ => {}
        }
        let set = set_of(items.iter().copied());
        items.sort_unstable();
        items.dedup();
        let stored: Vec<(u64, Id)> = (0..set.len())
            .map(|index| set.point(index).unwrap())
            .map(|point| (point.created_at, point.id))
            .collect();
        prop_assert_eq!(stored, items);
        prop_assert_eq!(set.point(set.len()), None);
    }

    #[test]
    fn 境界の位置は線形走査で数えた位置と一致する(
        items in vec(item(), 0..200),
        bound in item(),
        from in any::<Index>(),
    ) {
        let set = set_of(items);
        let bound = Point { created_at: bound.0, id: bound.1 };
        let expected = (0..set.len())
            .take_while(|index| set.point(*index).unwrap() < bound)
            .count();
        let from = from.index(expected + 1);
        prop_assert_eq!(set.first_not_below(bound, from), expected);
        prop_assert_eq!(set.first_not_below(Point::INFINITY, from), set.len());
    }

    #[test]
    fn 要素の間の境界は手前の要素より大きく次の要素以下になる(
        items in vec(item(), 2..100),
        index in any::<Index>(),
    ) {
        let set = set_of(items);
        prop_assume!(set.len() >= 2);
        let index = 1 + index.index(set.len() - 1);
        let bound = set.bound_before(index);
        prop_assert!(set.point(index - 1).unwrap() < bound);
        prop_assert!(bound <= set.point(index).unwrap());
    }

    #[test]
    fn 部分和で求めたフィンガープリントは全件を足した結果と一致する(
        len in 0..400u64,
        far in 0..200u64,
        start in any::<Index>(),
        end in any::<Index>(),
    ) {
        let far_items = (0..far).map(|n| (u64::from(u32::MAX) + 1 + n, scattered_id(1_000 + n)));
        let set = set_of((0..len).map(|n| (n, scattered_id(n))).chain(far_items));
        let points: Vec<Point> = (0..set.len()).map(|index| set.point(index).unwrap()).collect();
        let (start, end) = (start.index(points.len() + 1), end.index(points.len() + 1));
        let range = start.min(end)..start.max(end);
        prop_assert_eq!(set.fingerprint(range.clone()), naive_fingerprint(&points[range]));
    }

    #[test]
    fn 最初のメッセージは全範囲を覆い各範囲の中身は集合と一致する(
        items in vec(item(), 0..200),
        limit in FrameLimit::MIN..2_000,
    ) {
        let set = set_of(items);
        let points: Vec<Point> = (0..set.len()).map(|index| set.point(index).unwrap()).collect();
        let message = Client::new(&set, FrameLimit::new(limit).unwrap()).initiate();
        prop_assert!(message.len() <= limit);
        let ranges = all_ranges(&message).unwrap();
        prop_assert!(ranges.len() <= BUCKETS);
        prop_assert_eq!(ranges.last().unwrap().upper, Point::INFINITY);
        let mut lower = Point::START;
        for range in ranges {
            let within: Vec<Point> = (points.iter().copied())
                .filter(|point| (lower..range.upper).contains(point))
                .collect();
            match range.payload {
                Payload::Skip => prop_assert!(false),
                Payload::Fingerprint(fingerprint) => {
                    prop_assert_eq!(*fingerprint, naive_fingerprint(&within));
                }
                Payload::IdList(ids) => {
                    let expected: Vec<Id> = within.iter().map(|point| point.id).collect();
                    prop_assert_eq!(ids, expected);
                }
            }
            lower = range.upper;
        }
    }
}
