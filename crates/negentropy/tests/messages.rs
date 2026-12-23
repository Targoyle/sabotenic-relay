use sabotenic_negentropy::{
    Client, FrameLimit, FrameLimitError, Id, ItemSet, ItemSetBuilder, MessageError, Reconciliation,
    Server,
};

const EVERYTHING_AS_EMPTY_LIST: &str = "6100000200";

fn hex(text: &str) -> Vec<u8> {
    let digits: Vec<u8> = (text.chars())
        .filter(|digit| !digit.is_whitespace())
        .map(|digit| digit.to_digit(16).unwrap() as u8)
        .collect();
    let (pairs, rest) = digits.as_chunks::<2>();
    assert!(rest.is_empty());
    pairs.iter().map(|[high, low]| high << 4 | low).collect()
}

fn set_of(items: impl IntoIterator<Item = (u64, Id)>) -> ItemSet {
    let mut builder = ItemSetBuilder::new(10_000);
    for (created_at, id) in items {
        builder.add(created_at, id).unwrap();
    }
    builder.build()
}

fn limit(bytes: usize) -> FrameLimit {
    FrameLimit::new(bytes).unwrap()
}

fn respond(items: &ItemSet, message: &str) -> Result<Vec<u8>, MessageError> {
    Server::new(items, limit(4096)).respond(&hex(message))
}

fn reconcile(items: &ItemSet, message: &str) -> Result<Reconciliation, MessageError> {
    Client::new(items, limit(4096)).reconcile(&hex(message))
}

fn initiate(items: &ItemSet) -> Vec<u8> {
    Client::new(items, limit(4096)).initiate()
}

#[test]
fn 空の集合の最初のメッセージは全範囲の空のidリストになる() {
    assert_eq!(initiate(&set_of([])), hex(EVERYTHING_AS_EMPTY_LIST));
}

#[test]
fn 要素が少ない集合の最初のメッセージは全範囲のidリストになる() {
    let set = set_of([(20, [2; 32]), (10, [3; 32]), (10, [1; 32])]);
    let mut expected = hex("61 00 00 02 03");
    expected.extend([[1; 32], [3; 32], [2; 32]].concat());
    assert_eq!(initiate(&set), expected);
}

#[test]
fn 要素が32件の集合の最初のメッセージは16個のフィンガープリントになる() {
    let set = set_of((1..=32).map(|n| (1_000 + 10 * u64::from(n), [n; 32])));
    let expected = "61
        88 07 00 01 12a7b248579deb04f68dac6d3db20efd
        15 00 01 b8ea736abfbf609781fff6727eb9cd04
        15 00 01 7f2da089f1f529e21695158e4a2d6f43
        15 00 01 b7d83b680dbdf04ad2be2d723ad764b4
        15 00 01 d7f6aef48c8105c6a8d1edb11bc1f61d
        15 00 01 5a3b9f41ebacbc3c88d623fa11abd2c4
        15 00 01 078bc773005f176ba644460bd77f43d1
        15 00 01 c1d8d25dd3ad8c37678e17dfce54df61
        15 00 01 1b3faf13785b65bf5c6debbef6eb3b8b
        15 00 01 13fc235ac2e2604d7730473528b64691
        15 00 01 6db32635642a41b8167e4346e59ce8f2
        15 00 01 af9e87dc5ace9af9766108aeea1cd582
        15 00 01 cd20b9f83aa18e89dd323257ca0a6e09
        15 00 01 2198850980141c511aed175878f65040
        15 00 01 ca3d66888b97cac95e08951fff742c97
        00 00 01 15e52dde58a3e1e3e713e9cd6524dd88";
    assert_eq!(initiate(&set), hex(expected));
}

#[test]
fn 時刻が同じ要素の境界は共通部分より1バイト長いidの先頭になる() {
    let set = set_of((1..=32).map(|n| {
        let mut id = [n; 32];
        (id[0], id[1]) = (0xab, 0xcd);
        (1_700_000_000, id)
    }));
    let expected = "61
        86aacfe201 03 abcd03 01 8cfc97ee28ce531e585411580d15d03a
        01 03 abcd05 01 b19f4dbea58c18561ae178ed62db923a
        01 03 abcd07 01 78f986caa6b5741c02a3caf9a44a7966
        01 03 abcd09 01 33cae021f76f735e0c94d84a5b47d313
        01 03 abcd0b 01 0bd64b78103d98b52d881b3e953b0851
        01 03 abcd0d 01 df9b055cd8d6ffb20706b3f98096ecc6
        01 03 abcd0f 01 9e1e276b44fb966156fa38c12a166058
        01 03 abcd11 01 5d303ee36b174586c323638a22213a77
        01 03 abcd13 01 5be1665bac15268572b855f07d5104e6
        01 03 abcd15 01 c5d67e0c3e602ecec24bd6c8db07264c
        01 03 abcd17 01 d5f0c4f496c49361889263113c842985
        01 03 abcd19 01 53216b81cb7d16d4af57e540d58bbe01
        01 03 abcd1b 01 9d3845cdbfa76698fb2d8f212028437f
        01 03 abcd1d 01 2628db6bbfcfd24ed340652fbc54d5b2
        01 03 abcd1f 01 fe9d4020d2e4a00264e9c7098bd42dfe
        00 00 01 b89c85890d2612208453cb4e7db649df";
    assert_eq!(initiate(&set), hex(expected));
}

#[test]
fn 両方の集合が同じなら応答はバージョンだけになりクライアントは終了する() {
    for count in [0, 5, 100] {
        let set = set_of((0..count).map(|n| (u64::from(n), [n; 32])));
        let response = Server::new(&set, limit(4096)).respond(&initiate(&set));
        assert_eq!(response, Ok(vec![0x61]));
        assert_eq!(reconcile(&set, "61"), Ok(Reconciliation::default()));
    }
}

#[test]
fn サーバーはidリストに自分のidリストで応答しクライアントは差分を得る() {
    let server = set_of([(10, [1; 32]), (20, [2; 32])]);
    let client = set_of([(20, [2; 32]), (30, [3; 32])]);
    let response = Server::new(&server, limit(4096))
        .respond(&initiate(&client))
        .unwrap();
    let mut expected = hex("61 00 00 02 02");
    expected.extend([[1; 32], [2; 32]].concat());
    assert_eq!(response, expected);
    let found = Client::new(&client, limit(4096)).reconcile(&response);
    let expected = Reconciliation {
        have: vec![[3; 32]],
        need: vec![[1; 32]],
        next_message: None,
    };
    assert_eq!(found, Ok(expected));
}

#[test]
fn 応答のidリストに同じidが2回あっても差分には1件として数える() {
    let client = set_of([(20, [2; 32])]);
    let mut message = hex("61 00 00 02 04");
    message.extend([[1; 32], [2; 32], [2; 32], [1; 32]].concat());
    let expected = Reconciliation {
        have: vec![],
        need: vec![[1; 32]],
        next_message: None,
    };
    let found = Client::new(&client, limit(4096)).reconcile(&message);
    assert_eq!(found, Ok(expected));
}

#[test]
fn 要素が少ない範囲のフィンガープリントが違えばidリストで応答する() {
    let set = set_of([(10, [1; 32]), (20, [2; 32])]);
    let mut expected = hex("61 10 00 00 00 00 02 01");
    expected.extend([2; 32]);
    let message = "61 10 00 00 00 00 01 00000000000000000000000000000000";
    assert_eq!(respond(&set, message), Ok(expected));
}

#[test]
fn 連続するスキップと一致した範囲は1つのスキップにまとめ末尾のスキップは省く() {
    let set = set_of([(10, [1; 32]), (20, [2; 32]), (50, [3; 32])]);
    let message = "61
        06 00 00
        07 00 01 ce041765675ad4d93378e20bd3a7d0d9
        06 00 00
        10 00 02 00
        00 00 00";
    let mut expected = hex("61 11 00 00 10 00 02 01");
    expected.extend([2; 32]);
    assert_eq!(respond(&set, message), Ok(expected));
}

#[test]
fn 末尾が無限大でないメッセージの残りはスキップとみなす() {
    let set = set_of([(10, [1; 32]), (20, [2; 32])]);
    let mut expected = hex("61 10 00 02 01");
    expected.extend([1; 32]);
    assert_eq!(respond(&set, "61 10 00 02 00"), Ok(expected));
}

#[test]
fn フレームサイズの上限に達したらidリストを切って残りを1つのフィンガープリントで返す() {
    let ids = |range: std::ops::RangeInclusive<u8>| range.map(|n| [n; 32]).collect::<Vec<Id>>();
    let items = |range: std::ops::RangeInclusive<u8>| set_of(range.map(|n| (10, [n; 32])));
    let server = items(1..=200);
    let response = Server::new(&server, limit(1_024))
        .respond(&hex(EVERYTHING_AS_EMPTY_LIST))
        .unwrap();
    assert!(response.len() <= 1_024);
    let listed = response[5];
    assert_eq!(response[..6], [0x61, 11, 1, listed + 1, 2, listed]);
    let (list, rest) = response[6..].split_at(usize::from(listed) * 32);
    assert_eq!(list, ids(1..=listed).concat());
    assert_eq!(rest[..3], [0, 0, 1]);
    assert_eq!(rest.len(), 3 + 16);

    let client = items(listed + 1..=200);
    let found = Client::new(&client, limit(1_024))
        .reconcile(&response)
        .unwrap();
    assert_eq!(found.need, ids(1..=listed));
    assert_eq!(found.have, Vec::<Id>::new());
    assert_eq!(found.next_message, None);
}

#[test]
fn フレームサイズの上限に達したとき残りに自分の要素が無ければ空のidリストで終える() {
    let mismatches: Vec<u8> = (0..100)
        .flat_map(|_| [&[2, 0, 1][..], &[0; 16]].concat())
        .collect();
    let message = [&[0x61][..], &mismatches].concat();
    let response = Server::new(&set_of([]), limit(FrameLimit::MIN))
        .respond(&message)
        .unwrap();
    assert!(response.len() <= FrameLimit::MIN);
    let (ranges, rest) = response[1..].as_chunks::<4>();
    assert!(rest.is_empty());
    let (closing, listed) = ranges.split_last().unwrap();
    assert!(!listed.is_empty() && listed.len() < 100);
    assert!(listed.iter().all(|range| *range == [2, 0, 2, 0]));
    assert_eq!(*closing, [0, 0, 2, 0]);
}

#[test]
fn 対応していないバージョンにはサーバーが対応バージョンだけを返す() {
    let set = set_of([(10, [1; 32])]);
    for message in ["62", "62 00 00 02 00", "60 ff", "6f", "7f", "ff"] {
        assert_eq!(respond(&set, message), Ok(vec![0x61]), "{message}");
    }
}

#[test]
fn 対応していないバージョンの応答はクライアントではエラーになる() {
    let set = set_of([(10, [1; 32])]);
    assert_eq!(
        reconcile(&set, "60"),
        Err(MessageError::UnsupportedVersion(0x60))
    );
}

#[test]
fn 壊れたメッセージを理由ごとに区別して拒否する() {
    let set = set_of([(10, [1; 32]), (20, [2; 32])]);
    let too_long_list = |declared, available| MessageError::IdListTooLong {
        declared,
        available,
    };
    for (message, expected) in [
        ("", MessageError::Empty),
        ("00", MessageError::NotAVersion(0)),
        ("5f", MessageError::NotAVersion(0x5f)),
        ("61 81", MessageError::Truncated("a varint")),
        ("61 05", MessageError::Truncated("a varint")),
        ("61 05 00", MessageError::Truncated("a varint")),
        ("61 05 02 aa", MessageError::Truncated("an ID prefix")),
        ("61 05 00 01 aabb", MessageError::Truncated("a fingerprint")),
        ("61 80 05 00 00", MessageError::VarintNotMinimal),
        (
            "61 ffffffffffffffffffff 00 00",
            MessageError::VarintTooLarge,
        ),
        ("61 05 21 00", MessageError::IdPrefixTooLong(33)),
        (
            "61 05 81ffffffffffffffff7f 00",
            MessageError::IdPrefixTooLong(u64::MAX),
        ),
        ("61 05 00 03", MessageError::UnknownMode(3)),
        ("61 05 01 02 00 01 01 01 00", MessageError::RangeReversed),
        (
            "61 81ffffffffffffffff7f 00 00 03 00 00",
            MessageError::TimestampOutOfRange,
        ),
        (
            "61 81ffffffffffffffff7f 00 00 02 00 00",
            MessageError::TimestampOutOfRange,
        ),
        ("61 00 00 00 00 00 00", MessageError::RangeAfterInfinity),
        ("61 00 00 02 01", too_long_list(1, 0)),
        ("61 00 00 02 02 aabbcc", too_long_list(2, 3)),
        (
            "61 00 00 02 81ffffffffffffffff7f aa",
            too_long_list(u64::MAX, 1),
        ),
        ("61 00 00 02 8480808080808000 aa", too_long_list(1 << 51, 1)),
    ] {
        assert_eq!(respond(&set, message), Err(expected), "{message}");
        assert_eq!(reconcile(&set, message), Err(expected), "{message}");
    }
}

#[test]
fn フレームサイズの上限には下限がある() {
    let expected = FrameLimitError {
        given: FrameLimit::MIN - 1,
        min: FrameLimit::MIN,
    };
    assert_eq!(FrameLimit::new(FrameLimit::MIN - 1), Err(expected));
    assert_eq!(limit(FrameLimit::MIN).bytes(), FrameLimit::MIN);
}
