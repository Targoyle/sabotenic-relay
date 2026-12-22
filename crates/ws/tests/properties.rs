#[allow(dead_code)]
mod common;

use common::{Owned, decode_in_chunks};
use proptest::collection::vec;
use proptest::prelude::*;
use sabotenic_ws::{
    CloseCode, DecoderConfig, FrameHeader, MaskKey, OpCode, ProtocolError, Request, RequestError,
    Role, client, parse_request,
};

const LIMIT: usize = 100_000;

fn config(role: Role, accept_rsv1: bool) -> DecoderConfig {
    DecoderConfig {
        role,
        max_message_bytes: LIMIT,
        accept_rsv1,
    }
}

fn role() -> impl Strategy<Value = Role> {
    prop_oneof![Just(Role::Server), Just(Role::Client)]
}

fn payload() -> impl Strategy<Value = Vec<u8>> {
    let len = prop_oneof![
        8 => 0..200usize,
        2 => 120..135usize,
        1 => 65_530..65_545usize,
    ];
    (len, any::<u8>()).prop_map(|(len, seed)| {
        (0..len)
            .map(|i| (i as u8).wrapping_mul(31).wrapping_add(seed))
            .collect()
    })
}

fn data_message() -> impl Strategy<Value = Owned> {
    prop_oneof![
        ".{0,60}".prop_map(Owned::Text),
        payload().prop_map(Owned::Binary),
    ]
}

fn control_message() -> impl Strategy<Value = Owned> {
    prop_oneof![
        vec(any::<u8>(), 0..=125).prop_map(Owned::Ping),
        vec(any::<u8>(), 0..=125).prop_map(Owned::Pong),
    ]
}

#[derive(Clone, Debug)]
struct Plan {
    message: Owned,
    cuts: Vec<usize>,
    controls: Vec<Option<Owned>>,
    key: MaskKey,
}

fn plan() -> impl Strategy<Value = Plan> {
    (
        data_message(),
        vec(0..=1000usize, 0..5),
        vec(proptest::option::of(control_message()), 6),
        any::<MaskKey>(),
    )
        .prop_map(|(message, mut cuts, controls, key)| {
            cuts.sort_unstable();
            Plan {
                message,
                cuts,
                controls,
                key,
            }
        })
}

fn encode_plan_until_limit(
    plan: &Plan,
    receiver: Role,
    limit: usize,
    out: &mut Vec<u8>,
    expected: &mut Vec<Owned>,
) -> Result<(), ProtocolError> {
    let mask = (receiver == Role::Server).then_some(plan.key);
    let (first, payload) = match &plan.message {
        Owned::Text(text) => (OpCode::Text, text.as_bytes()),
        Owned::Binary(data) => (OpCode::Binary, data.as_slice()),
        _ => unreachable!("データのメッセージだけを作っている"),
    };
    let mut start = 0;
    let ends = plan.cuts.iter().map(|cut| payload.len() * cut / 1000);
    let count = plan.cuts.len() + 1;
    for (index, end) in ends.chain([payload.len()]).enumerate() {
        if let Some(control) = &plan.controls[index] {
            let (opcode, data) = match control {
                Owned::Ping(data) => (OpCode::Ping, data),
                Owned::Pong(data) => (OpCode::Pong, data),
                _ => unreachable!("ping と pong だけを作っている"),
            };
            FrameHeader {
                mask,
                ..FrameHeader::new(opcode)
            }
            .write_frame(out, data);
            expected.push(control.clone());
        }
        FrameHeader {
            opcode: if index == 0 {
                first
            } else {
                OpCode::Continuation
            },
            fin: index + 1 == count,
            rsv1: false,
            mask,
        }
        .write_frame(out, &payload[start..end]);
        if end > limit {
            return Err(ProtocolError::MessageTooLarge);
        }
        start = end;
    }
    expected.push(plan.message.clone());
    Ok(())
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(512))]

    #[test]
    fn messages_survive_any_fragmentation_and_chunking(
        role in role(),
        plans in vec(plan(), 0..5),
        sizes in vec(1..3000usize, 1..6),
        close in proptest::option::of((3000..5000u16, ".{0,20}")),
        key in any::<MaskKey>(),
    ) {
        let mut bytes = Vec::new();
        let mut expected = Vec::new();
        for plan in &plans {
            encode_plan_until_limit(plan, role, LIMIT, &mut bytes, &mut expected).unwrap();
        }
        let close = close.map(|(code, reason)| (CloseCode::new(code).unwrap(), reason));
        let borrowed = close.as_ref().map(|(code, reason)| (*code, reason.as_str()));
        match role {
            Role::Server => client::encode_close(&mut bytes, borrowed, key),
            Role::Client => sabotenic_ws::encode_close(&mut bytes, borrowed),
        }
        expected.push(Owned::Close(close));
        prop_assert_eq!(
            decode_in_chunks(config(role, false), &bytes, &sizes),
            (expected, None)
        );
    }

    #[test]
    fn small_size_limits_stop_at_the_same_point_for_any_chunking(
        role in role(),
        limit in 0..300usize,
        plans in vec(plan(), 1..6),
        sizes in vec(1..400usize, 1..6),
    ) {
        let mut bytes = Vec::new();
        let mut messages = Vec::new();
        let error = plans
            .iter()
            .try_for_each(|plan| {
                encode_plan_until_limit(plan, role, limit, &mut bytes, &mut messages)
            })
            .err();
        let config = DecoderConfig {
            max_message_bytes: limit,
            ..config(role, false)
        };
        let expected = (messages, error);
        prop_assert_eq!(&expected, &decode_in_chunks(config, &bytes, &[]));
        prop_assert_eq!(&expected, &decode_in_chunks(config, &bytes, &[1]));
        prop_assert_eq!(&expected, &decode_in_chunks(config, &bytes, &sizes));
    }

    #[test]
    fn arbitrary_bytes_give_the_same_result_for_any_chunking(
        role in role(),
        accept_rsv1 in any::<bool>(),
        bytes in vec(any::<u8>(), 0..600),
        sizes in vec(1..50usize, 1..6),
    ) {
        let config = config(role, accept_rsv1);
        let whole = decode_in_chunks(config, &bytes, &[]);
        prop_assert_eq!(&whole, &decode_in_chunks(config, &bytes, &[1]));
        prop_assert_eq!(&whole, &decode_in_chunks(config, &bytes, &sizes));
    }

    #[test]
    fn corrupted_frames_give_the_same_result_for_any_chunking(
        role in role(),
        accept_rsv1 in any::<bool>(),
        plans in vec(plan(), 1..4),
        edits in vec((any::<prop::sample::Index>(), any::<u8>()), 1..4),
        sizes in vec(1..2000usize, 1..6),
    ) {
        let mut bytes = Vec::new();
        for plan in &plans {
            encode_plan_until_limit(plan, role, LIMIT, &mut bytes, &mut Vec::new()).unwrap();
        }
        for (index, value) in &edits {
            let index = index.index(bytes.len());
            bytes[index] = *value;
        }
        let config = config(role, accept_rsv1);
        let whole = decode_in_chunks(config, &bytes, &[]);
        prop_assert_eq!(&whole, &decode_in_chunks(config, &bytes, &[1]));
        prop_assert_eq!(&whole, &decode_in_chunks(config, &bytes, &sizes));
    }

    #[test]
    fn arbitrary_heads_do_not_panic(
        bytes in prop_oneof![
            vec(any::<u8>(), 0..300),
            "(\r\n|\n){0,2}(GET|POST) [ -~]{0,30} HTTP/1\\.[01](\r\n|\n)(Host: a\r\n){0,2}\
             ([ -~]{0,40}(\r\n|\n)){0,6}(\r\n|\n)"
                .prop_map(String::into_bytes),
            "GET / HTTP/1.1\r\nHost: a\r\nUpgrade: websocket\r\nConnection: upgrade\r\n\
             Sec-WebSocket-Version: 13\r\nSec-WebSocket-Key: [A-Za-z0-9+/=]{20,26}\r\n\
             Sec-WebSocket-Extensions: [a-z0-9=;,\" \\\\-]{0,40}\r\n\r\n"
                .prop_map(String::into_bytes),
        ],
        limit in 0..400usize,
    ) {
        let whole = parse_request(&bytes, limit);
        if let Ok(Some(request)) = &whole {
            prop_assert!(request.head_len() <= limit.min(bytes.len()));
            touch(request);
        }
        let first = (0..=bytes.len())
            .map(|len| parse_request(&bytes[..len], limit))
            .find(|result| !matches!(result, Ok(None)));
        prop_assert_eq!(first.map(summary), summary_or_none(whole));
    }
}

fn touch(request: &Request<'_>) {
    let _ = (request.path(), request.query(), request.upgrade());
    let _ = request.accepts("application/nostr+json");
    let _ = request.subprotocols().count() + request.deflate_offers().count();
    let _ = (request.x_real_ip(), request.last_x_forwarded_for());
}

fn summary(result: Result<Option<Request<'_>>, RequestError>) -> Result<usize, RequestError> {
    result.map(|request| request.map_or(0, |request| request.head_len()))
}

fn summary_or_none(
    result: Result<Option<Request<'_>>, RequestError>,
) -> Option<Result<usize, RequestError>> {
    match result {
        Ok(None) => None,
        result => Some(summary(result)),
    }
}
