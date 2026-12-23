use std::collections::BTreeSet;

use proptest::{collection::vec, prelude::*, sample::Index};
use sabotenic_negentropy::{Client, FrameLimit, Id, ItemSet, ItemSetBuilder, Server};

type Item = (u64, Id);

const UNLIMITED: usize = usize::MAX;

#[derive(Debug, Default)]
struct Outcome {
    have: Vec<Id>,
    need: Vec<Id>,
    messages: usize,
}

fn set_of(items: &[Item]) -> ItemSet {
    let mut builder = ItemSetBuilder::new(items.len());
    for (created_at, id) in items {
        builder.add(*created_at, *id).unwrap();
    }
    builder.build()
}

fn synchronize(
    client_items: &[Item],
    client_limit: usize,
    server_items: &[Item],
    server_limit: usize,
) -> Outcome {
    let (client_set, server_set) = (set_of(client_items), set_of(server_items));
    let client = Client::new(&client_set, FrameLimit::new(client_limit).unwrap());
    let server = Server::new(&server_set, FrameLimit::new(server_limit).unwrap());
    let most_messages = 100 + 20 * (client_items.len() + server_items.len());
    let mut outcome = Outcome::default();
    let mut next = Some(client.initiate());
    while let Some(message) = next {
        assert!(message.len() <= client_limit);
        let response = server.respond(&message).unwrap();
        assert!(response.len() <= server_limit);
        let found = client.reconcile(&response).unwrap();
        outcome.have.extend(found.have);
        outcome.need.extend(found.need);
        outcome.messages += 2;
        assert!(outcome.messages <= most_messages);
        next = found.next_message;
    }
    outcome
}

fn ids_only_in(items: &[Item], others: &[Item]) -> BTreeSet<Id> {
    let others: BTreeSet<&Item> = others.iter().collect();
    (items.iter())
        .filter(|item| !others.contains(item))
        .map(|(_, id)| *id)
        .collect()
}

fn unique(ids: &[Id]) -> BTreeSet<Id> {
    ids.iter().copied().collect()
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

fn frame_limit() -> impl Strategy<Value = usize> {
    prop_oneof![
        Just(FrameLimit::MIN),
        FrameLimit::MIN..600,
        600..5_000usize,
        Just(UNLIMITED),
    ]
}

fn timestamp_of(id: &Id, spread: u64) -> u64 {
    let created_at = u64::from(id[31]) * 256 + u64::from(id[30]);
    match created_at % 50 {
        0 => u64::from(u32::MAX) - 1 + created_at % 4,
        1 => u64::MAX - 1 - created_at % 4,
        _ => created_at % spread,
    }
}

fn crowded_pool() -> impl Strategy<Value = Vec<Item>> {
    let byte = || prop_oneof![Just(0u8), Just(1), Just(0xff)];
    let id = (byte(), byte(), any::<u8>(), byte(), byte()).prop_map(
        |(first, second, middle, time, more_time)| {
            let seed = u64::from_be_bytes([0, 0, 0, first, second, middle, time, more_time]);
            let mut id = [0; 32];
            id[17..30].copy_from_slice(&scattered_id(seed)[..13]);
            (id[0], id[1], id[16], id[30], id[31]) = (first, second, middle, time, more_time);
            id
        },
    );
    (vec(id, 0..200), 1..5u64).prop_map(|(ids, spread)| {
        let ids: BTreeSet<Id> = ids.into_iter().collect();
        (ids.into_iter())
            .map(|id| (timestamp_of(&id, spread), id))
            .collect()
    })
}

fn scattered_pool() -> impl Strategy<Value = Vec<Item>> {
    (0..1_500u64, any::<u64>(), 1..100_000u64).prop_map(|(len, seed, spread)| {
        (0..len)
            .map(|n| scattered_id(seed.wrapping_add(n)))
            .map(|id| (timestamp_of(&id, spread), id))
            .collect()
    })
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Owner {
    Client,
    Server,
    Both,
}

fn two_sets() -> impl Strategy<Value = (Vec<Item>, Vec<Item>)> {
    let shares = prop_oneof![
        Just((1, 1, 98)),
        Just((10, 10, 80)),
        Just((50, 50, 0)),
        Just((0, 100, 0)),
        Just((100, 0, 0)),
        Just((0, 0, 100)),
        Just((0, 5, 95)),
        Just((90, 1, 9)),
    ];
    let pool = prop_oneof![crowded_pool(), scattered_pool()];
    (pool, shares, any::<u64>()).prop_map(|(pool, (client, server, _), seed)| {
        let owner_of = |id: &Id| {
            let draw = (id.iter()).fold(seed | 1, |state, byte| {
                (state ^ u64::from(*byte)).wrapping_mul(0x0100_0000_01b3)
            }) >> 32;
            match draw % 100 {
                share if share < client => Owner::Client,
                share if share < client + server => Owner::Server,
                _ => Owner::Both,
            }
        };
        let owned_by = |owner: Owner| -> Vec<Item> {
            (pool.iter().copied())
                .filter(|(_, id)| [owner, Owner::Both].contains(&owner_of(id)))
                .collect()
        };
        (owned_by(Owner::Client), owned_by(Owner::Server))
    })
}

#[test]
fn 片方だけが要素を持つ集合もすべての差分が求まる() {
    let items: Vec<Item> = (0..5_000).map(|n| (n / 3, scattered_id(n))).collect();
    for limit in [FrameLimit::MIN, 4_096, UNLIMITED] {
        let uploading = synchronize(&items, limit, &[], limit);
        assert_eq!(unique(&uploading.have), ids_only_in(&items, &[]));
        assert_eq!(uploading.need, Vec::<Id>::new());
        let downloading = synchronize(&[], limit, &items, limit);
        assert_eq!(unique(&downloading.need), ids_only_in(&items, &[]));
        assert_eq!(downloading.have, Vec::<Id>::new());
    }
}

#[test]
fn 差分が1件ならメッセージの往復は集合の大きさの対数で終わる() {
    let items: Vec<Item> = (0..50_000).map(|n| (n, scattered_id(n))).collect();
    let mut fewer = items.clone();
    let (_, missing) = fewer.remove(31_415);
    let outcome = synchronize(&fewer, UNLIMITED, &items, UNLIMITED);
    assert_eq!(outcome.need, [missing]);
    assert_eq!(outcome.have, Vec::<Id>::new());
    assert!(outcome.messages <= 6, "{}", outcome.messages);
}

proptest! {
    #[test]
    fn やり取りを終えると2つの集合の差分が正しく求まる(
        (client, server) in two_sets(),
        client_limit in frame_limit(),
        server_limit in frame_limit(),
    ) {
        let outcome = synchronize(&client, client_limit, &server, server_limit);
        prop_assert_eq!(unique(&outcome.have), ids_only_in(&client, &server));
        prop_assert_eq!(unique(&outcome.need), ids_only_in(&server, &client));
    }

    #[test]
    fn フレームサイズの上限に達しなければ同じ差分を2回報告しない((client, server) in two_sets()) {
        let outcome = synchronize(&client, UNLIMITED, &server, UNLIMITED);
        prop_assert_eq!(unique(&outcome.have).len(), outcome.have.len());
        prop_assert_eq!(unique(&outcome.need).len(), outcome.need.len());
    }

    #[test]
    fn 任意のバイト列を渡してもpanicせず応答は上限を超えない(
        items in crowded_pool(),
        mut message in vec(any::<u8>(), 0..300),
        starts_with_version in any::<bool>(),
        limit in frame_limit(),
    ) {
        if starts_with_version {
            message.insert(0, 0x61);
        }
        check_any_message(&items, limit, &message)?;
    }

    #[test]
    fn 正しいメッセージの一部を変えてもpanicせず応答は上限を超えない(
        (client, server) in two_sets(),
        changes in vec((any::<Index>(), any::<u8>()), 1..5),
        kept in any::<Index>(),
        cuts in any::<bool>(),
        limit in frame_limit(),
    ) {
        let client_set = set_of(&client);
        let mut message = Client::new(&client_set, FrameLimit::new(limit).unwrap()).initiate();
        for (position, byte) in changes {
            let position = position.index(message.len());
            message[position] = byte;
        }
        if cuts {
            message.truncate(kept.index(message.len()));
        }
        check_any_message(&server, limit, &message)?;
    }
}

fn check_any_message(items: &[Item], limit: usize, message: &[u8]) -> Result<(), TestCaseError> {
    let set = set_of(items);
    let frame_limit = FrameLimit::new(limit).unwrap();
    if let Ok(response) = Server::new(&set, frame_limit).respond(message) {
        prop_assert!(response.len() <= limit);
    }
    if let Ok(found) = Client::new(&set, frame_limit).reconcile(message) {
        prop_assert!(found.next_message.is_none_or(|next| next.len() <= limit));
        prop_assert!(found.have.len() <= set.len());
        prop_assert!(found.need.len() * 32 <= message.len());
    }
    Ok(())
}
