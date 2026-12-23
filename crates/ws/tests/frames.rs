#[allow(dead_code)]
mod common;

use common::{Owned, decode_in_chunks, feed};
use sabotenic_ws::{
    CloseCode, Decoder, DecoderConfig, FrameHeader, MAX_CONTROL_PAYLOAD, Message, OpCode,
    ProtocolError, Role, client, encode_binary, encode_close, encode_ping, encode_pong,
    encode_text,
};

const KEY: [u8; 4] = [0x37, 0xfa, 0x21, 0x3d];

const SERVER: DecoderConfig = DecoderConfig {
    role: Role::Server,
    max_message_bytes: 1 << 20,
    accept_rsv1: false,
};
const CLIENT: DecoderConfig = DecoderConfig {
    role: Role::Client,
    ..SERVER
};

fn decode(config: DecoderConfig, bytes: &[u8]) -> (Vec<Owned>, Option<ProtocolError>) {
    let whole = decode_in_chunks(config, bytes, &[]);
    assert_eq!(whole, decode_in_chunks(config, bytes, &[1]));
    whole
}

fn frame(opcode: OpCode, fin: bool, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    FrameHeader {
        fin,
        mask: Some(KEY),
        ..FrameHeader::new(opcode)
    }
    .write_frame(&mut out, payload);
    out
}

#[test]
fn rfc6455_section_5_7_examples() {
    let hello = || Owned::Text("Hello".into());
    let cases: [(DecoderConfig, &[u8], Owned); 7] = [
        (CLIENT, b"\x81\x05\x48\x65\x6c\x6c\x6f", hello()),
        (
            SERVER,
            b"\x81\x85\x37\xfa\x21\x3d\x7f\x9f\x4d\x51\x58",
            hello(),
        ),
        (CLIENT, b"\x01\x03\x48\x65\x6c\x80\x02\x6c\x6f", hello()),
        (
            CLIENT,
            b"\x89\x05\x48\x65\x6c\x6c\x6f",
            Owned::Ping(b"Hello".into()),
        ),
        (
            SERVER,
            b"\x8a\x85\x37\xfa\x21\x3d\x7f\x9f\x4d\x51\x58",
            Owned::Pong(b"Hello".into()),
        ),
        (
            CLIENT,
            &[&b"\x82\x7e\x01\x00"[..], &[7; 256]].concat(),
            Owned::Binary(vec![7; 256]),
        ),
        (
            CLIENT,
            &[
                &b"\x82\x7f\x00\x00\x00\x00\x00\x01\x00\x00"[..],
                &[7; 65536],
            ]
            .concat(),
            Owned::Binary(vec![7; 65536]),
        ),
    ];
    for (config, bytes, expected) in cases {
        assert_eq!(decode(config, bytes), (vec![expected], None));
    }

    let mut out = Vec::new();
    encode_text(&mut out, "Hello");
    client::encode_text(&mut out, "Hello", KEY);
    encode_ping(&mut out, b"Hello").unwrap();
    client::encode_pong(&mut out, b"Hello", KEY).unwrap();
    assert_eq!(
        out,
        b"\x81\x05\x48\x65\x6c\x6c\x6f\
          \x81\x85\x37\xfa\x21\x3d\x7f\x9f\x4d\x51\x58\
          \x89\x05\x48\x65\x6c\x6c\x6f\
          \x8a\x85\x37\xfa\x21\x3d\x7f\x9f\x4d\x51\x58"
    );
}

#[test]
fn length_boundaries_round_trip_in_both_directions() {
    for len in [0, 1, 125, 126, 127, 65535, 65536, 65537] {
        let data: Vec<u8> = (0..len).map(|i| i as u8).collect();
        let expected = (vec![Owned::Binary(data.clone())], None);

        let mut out = Vec::new();
        client::encode_binary(&mut out, &data, KEY);
        assert_eq!(decode(SERVER, &out), expected, "len={len}");

        out.clear();
        encode_binary(&mut out, &data);
        assert_eq!(decode(CLIENT, &out), expected, "len={len}");
    }
}

#[test]
fn control_frames_may_interrupt_a_fragmented_message() {
    let bytes = [
        frame(OpCode::Text, false, b"a\xe3"),
        frame(OpCode::Ping, true, b"1"),
        frame(OpCode::Continuation, false, b"\x81"),
        frame(OpCode::Pong, true, &[2; 125]),
        frame(OpCode::Continuation, false, b""),
        frame(OpCode::Ping, true, b""),
        frame(OpCode::Continuation, true, b"\x82b"),
        frame(OpCode::Binary, true, b"next"),
    ]
    .concat();
    let expected = vec![
        Owned::Ping(b"1".into()),
        Owned::Pong(vec![2; 125]),
        Owned::Ping(vec![]),
        Owned::Text("aあb".into()),
        Owned::Binary(b"next".into()),
    ];
    assert_eq!(decode(SERVER, &bytes), (expected.clone(), None));
    for size in 2..40 {
        assert_eq!(
            decode_in_chunks(SERVER, &bytes, &[size]),
            (expected.clone(), None),
            "size={size}"
        );
    }
}

#[test]
fn empty_fragments_make_an_empty_message() {
    let bytes = [
        frame(OpCode::Text, false, b""),
        frame(OpCode::Continuation, false, b""),
        frame(OpCode::Continuation, true, b""),
    ]
    .concat();
    assert_eq!(
        decode(SERVER, &bytes),
        (vec![Owned::Text(String::new())], None)
    );
}

#[test]
fn close_payloads() {
    let mut out = Vec::new();
    client::encode_close(&mut out, None, KEY);
    assert_eq!(decode(SERVER, &out), (vec![Owned::Close(None)], None));

    out.clear();
    client::encode_close(&mut out, Some((CloseCode::GOING_AWAY, "またね")), KEY);
    let expected = Owned::Close(Some((CloseCode::GOING_AWAY, "またね".into())));
    assert_eq!(decode(SERVER, &out), (vec![expected], None));

    for (code, valid) in [
        (0, false),
        (999, false),
        (1000, true),
        (1003, true),
        (1004, false),
        (1005, false),
        (1006, false),
        (1007, true),
        (1014, true),
        (1015, false),
        (1016, false),
        (2999, false),
        (3000, true),
        (4999, true),
        (5000, false),
        (65535, false),
    ] {
        let bytes = frame(OpCode::Close, true, &u16::to_be_bytes(code));
        let expected = if valid {
            let code = CloseCode::new(code).unwrap();
            (vec![Owned::Close(Some((code, String::new())))], None)
        } else {
            (vec![], Some(ProtocolError::CloseCode(code)))
        };
        assert_eq!(decode(SERVER, &bytes), expected, "code={code}");
    }
}

#[test]
fn everything_after_close_is_ignored() {
    let mut bytes = frame(OpCode::Text, false, b"never finished");
    bytes.extend(frame(OpCode::Close, true, b""));
    bytes.extend(b"\xff\xff\xff garbage");
    assert_eq!(decode(SERVER, &bytes), (vec![Owned::Close(None)], None));

    let mut decoder = Decoder::new(SERVER);
    let mut messages = Vec::new();
    feed(&mut decoder, &bytes, &mut messages).unwrap();
    assert_eq!(decoder.heap_bytes(), 0);
    feed(
        &mut decoder,
        &frame(OpCode::Text, true, b"x"),
        &mut messages,
    )
    .unwrap();
    assert_eq!(messages, [Owned::Close(None)]);
}

#[test]
fn every_protocol_violation_is_reported() {
    use ProtocolError as E;
    let start = frame(OpCode::Text, false, b"a");
    let long = |second: u8, len: &[u8]| [&[0x82, second], len, &KEY].concat();
    let cases: Vec<(&str, DecoderConfig, Vec<u8>, E, u16)> = vec![
        (
            "マスクが無い",
            SERVER,
            b"\x81\x01a".into(),
            E::UnmaskedFrame,
            1002,
        ),
        (
            "マスクがある",
            CLIENT,
            frame(OpCode::Text, true, b"a"),
            E::MaskedFrame,
            1002,
        ),
        ("RSV1", SERVER, vec![0xc1, 0x80], E::ReservedBits, 1002),
        ("RSV2", SERVER, vec![0xa1, 0x80], E::ReservedBits, 1002),
        ("RSV3", SERVER, vec![0x91, 0x80], E::ReservedBits, 1002),
        (
            "オペコード 3",
            SERVER,
            vec![0x83, 0x80],
            E::UnknownOpcode(3),
            1002,
        ),
        (
            "オペコード 15",
            SERVER,
            vec![0x8f, 0x80],
            E::UnknownOpcode(15),
            1002,
        ),
        (
            "分割された ping",
            SERVER,
            vec![0x09, 0x80],
            E::FragmentedControl,
            1002,
        ),
        (
            "126 バイトの ping",
            SERVER,
            vec![0x89, 0xfe, 0, 126],
            E::ControlTooLong,
            1002,
        ),
        (
            "64 ビットの長さの close",
            SERVER,
            vec![0x88, 0xff],
            E::ControlTooLong,
            1002,
        ),
        (
            "125 を 16 ビットで書く",
            SERVER,
            long(0xfe, &125u16.to_be_bytes()),
            E::NonMinimalLength,
            1002,
        ),
        (
            "65535 を 64 ビットで書く",
            SERVER,
            long(0xff, &65535u64.to_be_bytes()),
            E::NonMinimalLength,
            1002,
        ),
        (
            "64 ビットの長さの最上位ビット",
            SERVER,
            long(0xff, &(1u64 << 63).to_be_bytes()),
            E::LengthOverflow,
            1002,
        ),
        (
            "先頭フレームの無い継続フレーム",
            SERVER,
            frame(OpCode::Continuation, true, b"a"),
            E::UnexpectedContinuation,
            1002,
        ),
        (
            "継続フレーム待ちで始まる text",
            SERVER,
            [&start[..], &frame(OpCode::Text, true, b"b")].concat(),
            E::ExpectedContinuation,
            1002,
        ),
        (
            "継続フレーム待ちで始まる binary",
            SERVER,
            [&start[..], &frame(OpCode::Binary, false, b"b")].concat(),
            E::ExpectedContinuation,
            1002,
        ),
        (
            "UTF-8 ではない text",
            SERVER,
            frame(OpCode::Text, true, b"a\xff"),
            E::InvalidUtf8,
            1007,
        ),
        (
            "文字の途中で終わる、分割された text",
            SERVER,
            [&start[..], &frame(OpCode::Continuation, true, b"\xe3\x81")].concat(),
            E::InvalidUtf8,
            1007,
        ),
        (
            "1 バイトの close",
            SERVER,
            frame(OpCode::Close, true, b"\x03"),
            E::ClosePayloadLength,
            1002,
        ),
        (
            "UTF-8 ではない close の理由",
            SERVER,
            frame(OpCode::Close, true, b"\x03\xe8\xff"),
            E::InvalidUtf8,
            1007,
        ),
        (
            "上限を超える長さ",
            SERVER,
            long(0xff, &(SERVER.max_message_bytes as u64 + 1).to_be_bytes()),
            E::MessageTooLarge,
            1009,
        ),
        (
            "最大の長さ",
            SERVER,
            long(0xff, &(u64::MAX >> 1).to_be_bytes()),
            E::MessageTooLarge,
            1009,
        ),
    ];
    for (name, config, bytes, error, code) in cases {
        assert_eq!(decode(config, &bytes), (vec![], Some(error)), "{name}");
        assert_eq!(error.close_code().as_u16(), code, "{name}");
    }
}

#[test]
fn errors_are_final_and_come_after_earlier_messages() {
    let mut bytes = frame(OpCode::Text, true, b"ok");
    bytes.extend(b"\x81\x01a");
    bytes.extend(frame(OpCode::Text, true, b"unreachable"));
    let expected = (
        vec![Owned::Text("ok".into())],
        Some(ProtocolError::UnmaskedFrame),
    );
    assert_eq!(decode(SERVER, &bytes), expected);

    let mut decoder = Decoder::new(SERVER);
    let mut messages = Vec::new();
    assert!(feed(&mut decoder, &bytes, &mut messages).is_err());
    assert_eq!(
        feed(
            &mut decoder,
            &frame(OpCode::Text, true, b"x"),
            &mut messages
        ),
        Err(ProtocolError::UnmaskedFrame)
    );
    assert_eq!(messages.len(), 1);
}

#[test]
fn size_limit_counts_the_whole_message() {
    let config = DecoderConfig {
        max_message_bytes: 10,
        ..SERVER
    };
    assert_eq!(
        decode(config, &frame(OpCode::Binary, true, &[1; 10])),
        (vec![Owned::Binary(vec![1; 10])], None)
    );
    assert_eq!(
        decode(config, &frame(OpCode::Binary, true, &[1; 11])),
        (vec![], Some(ProtocolError::MessageTooLarge))
    );

    let mut bytes = frame(OpCode::Binary, false, &[1; 6]);
    bytes.extend(frame(OpCode::Ping, true, &[2; 100]));
    let mut exact = bytes.clone();
    exact.extend(frame(OpCode::Continuation, true, &[1; 4]));
    assert_eq!(
        decode(config, &exact),
        (
            vec![Owned::Ping(vec![2; 100]), Owned::Binary(vec![1; 10])],
            None
        )
    );
    bytes.extend(frame(OpCode::Continuation, false, &[1; 5]));
    assert_eq!(
        decode(config, &bytes),
        (
            vec![Owned::Ping(vec![2; 100])],
            Some(ProtocolError::MessageTooLarge)
        )
    );
}

#[test]
fn size_limit_is_checked_before_the_payload_arrives() {
    let mut decoder = Decoder::new(SERVER);
    let len = SERVER.max_message_bytes as u64 + 1;
    let header = [&[0x82, 0xff][..], &len.to_be_bytes()].concat();
    assert_eq!(
        feed(&mut decoder, &header, &mut Vec::new()),
        Err(ProtocolError::MessageTooLarge)
    );
    assert_eq!(decoder.heap_bytes(), 0);
}

#[test]
fn rsv1_can_be_passed_through() {
    let config = DecoderConfig {
        accept_rsv1: true,
        ..SERVER
    };
    let compressed = |opcode, fin, payload: &[u8]| {
        let mut out = Vec::new();
        FrameHeader {
            fin,
            rsv1: true,
            mask: Some(KEY),
            opcode,
        }
        .write_frame(&mut out, payload);
        out
    };
    let bytes = [
        compressed(OpCode::Text, true, b"\xff\xfe"),
        compressed(OpCode::Binary, false, b"\x01"),
        frame(OpCode::Continuation, true, b"\x02"),
        frame(OpCode::Text, true, b"plain"),
    ]
    .concat();
    assert_eq!(
        decode(config, &bytes),
        (
            vec![
                Owned::Compressed(true, vec![0xff, 0xfe]),
                Owned::Compressed(false, vec![1, 2]),
                Owned::Text("plain".into()),
            ],
            None
        )
    );
    let start = compressed(OpCode::Text, false, b"a");
    for opcode in [OpCode::Continuation, OpCode::Ping, OpCode::Close] {
        let bytes = [&start[..], &compressed(opcode, true, b"")].concat();
        assert_eq!(
            decode(config, &bytes),
            (vec![], Some(ProtocolError::ReservedBits)),
            "{opcode:?}"
        );
    }
}

#[test]
fn whole_messages_are_borrowed_from_the_input() {
    let mut bytes = frame(OpCode::Text, true, &[b'a'; 500]);
    let range = bytes.as_ptr_range();
    let mut decoder = Decoder::new(SERVER);
    let mut input = bytes.as_mut_slice();
    let Ok(Some(Message::Text(text))) = decoder.decode(&mut input) else {
        panic!("text メッセージを期待した");
    };
    assert!(range.contains(&text.as_ptr()));
    assert_eq!(decoder.heap_bytes(), 0);
}

#[test]
fn memory_follows_what_has_arrived() {
    let len = 1 << 20;
    let bytes = frame(OpCode::Binary, true, &vec![3; len]);
    let mut decoder = Decoder::new(SERVER);
    let mut messages = Vec::new();
    assert!(decoder.is_idle());

    feed(&mut decoder, &bytes[..14], &mut messages).unwrap();
    assert_eq!(decoder.heap_bytes(), 0);
    assert!(!decoder.is_idle());

    let mut arrived = 0;
    for chunk in bytes[14..].chunks(1500) {
        feed(&mut decoder, chunk, &mut messages).unwrap();
        arrived += chunk.len();
        if arrived < len {
            assert!(decoder.heap_bytes() <= (arrived * 2).max(4096).min(len));
        }
    }
    assert_eq!(messages, [Owned::Binary(vec![3; len])]);
    assert_eq!(decoder.heap_bytes(), 0);
    assert!(decoder.is_idle());

    let small = frame(OpCode::Text, true, &[b'a'; 500]);
    feed(&mut decoder, &small[..100], &mut messages).unwrap();
    assert_eq!(decoder.heap_bytes(), 500);
}

#[test]
fn fragments_and_interrupting_pings_stay_within_the_memory_limit() {
    let limit = 20_000;
    let config = DecoderConfig {
        max_message_bytes: limit,
        ..SERVER
    };
    let fragments = 40;
    let mut bytes = Vec::new();
    for index in 0..fragments {
        let opcode = if index == 0 {
            OpCode::Binary
        } else {
            OpCode::Continuation
        };
        let last = index + 1 == fragments;
        bytes.extend(frame(opcode, last, &vec![7; limit / fragments]));
        if !last {
            bytes.extend(frame(OpCode::Ping, true, &[9; MAX_CONTROL_PAYLOAD]));
        }
    }
    for size in [1, 50, 333, 1500, 7000] {
        let mut decoder = Decoder::new(config);
        let mut messages = Vec::new();
        let mut arrived = 0;
        for chunk in bytes.chunks(size) {
            feed(&mut decoder, chunk, &mut messages).unwrap();
            arrived += chunk.len();
            let for_the_message = (arrived * 2).max(4096).min(limit);
            assert!(decoder.heap_bytes() <= for_the_message + MAX_CONTROL_PAYLOAD);
        }
        assert_eq!(messages.len(), fragments);
        assert_eq!(messages.last(), Some(&Owned::Binary(vec![7; limit])));
        assert_eq!(decoder.heap_bytes(), 0);
    }
}

#[test]
fn a_split_ping_adds_at_most_its_own_payload_to_a_full_message() {
    let limit = 10_000;
    let mut decoder = Decoder::new(DecoderConfig {
        max_message_bytes: limit,
        ..SERVER
    });
    let mut messages = Vec::new();
    let full = frame(OpCode::Binary, false, &vec![7; limit]);
    feed(&mut decoder, &full, &mut messages).unwrap();
    assert_eq!(decoder.heap_bytes(), limit);
    let ping = frame(OpCode::Ping, true, &[9; MAX_CONTROL_PAYLOAD]);
    feed(&mut decoder, &ping[..100], &mut messages).unwrap();
    assert_eq!(decoder.heap_bytes(), limit + MAX_CONTROL_PAYLOAD);
    feed(&mut decoder, &ping[100..], &mut messages).unwrap();
    assert_eq!(messages, [Owned::Ping(vec![9; MAX_CONTROL_PAYLOAD])]);
}

#[test]
fn invalid_text_is_released_before_the_error_is_returned() {
    let mut decoder = Decoder::new(SERVER);
    let mut invalid = vec![b'a'; 100_000];
    invalid.push(0xff);
    let bytes = frame(OpCode::Text, true, &invalid);
    let (first, second) = bytes.split_at(90_000);
    feed(&mut decoder, first, &mut Vec::new()).unwrap();
    assert!(decoder.heap_bytes() >= 80_000);
    let mut second = second.to_vec();
    assert_eq!(
        decoder.decode(&mut second.as_mut_slice()),
        Err(ProtocolError::InvalidUtf8)
    );
    assert_eq!(decoder.heap_bytes(), 0);
}

#[test]
fn an_unfinished_message_is_released_when_close_is_returned() {
    let reason = "a".repeat(100);
    let mut close = Vec::new();
    client::encode_close(&mut close, Some((CloseCode::NORMAL, &reason)), KEY);
    for (split_at, held_for_close) in [(0, 0), (50, MAX_CONTROL_PAYLOAD)] {
        let mut decoder = Decoder::new(SERVER);
        let mut messages = Vec::new();
        let unfinished = frame(OpCode::Text, false, &[b'a'; 100_000]);
        feed(&mut decoder, &unfinished, &mut messages).unwrap();
        feed(&mut decoder, &close[..split_at], &mut messages).unwrap();
        assert!(decoder.heap_bytes() >= 100_000);

        let mut rest = close[split_at..].to_vec();
        let mut input = rest.as_mut_slice();
        let Ok(Some(Message::Close(Some(received)))) = decoder.decode(&mut input) else {
            panic!("close メッセージを期待した");
        };
        assert_eq!(received.reason, reason);
        assert!(decoder.heap_bytes() <= held_for_close);
    }
}

#[test]
fn an_unfinished_message_keeps_its_number_until_it_is_finished() {
    let mut decoder = Decoder::new(SERVER);
    let mut messages = Vec::new();
    let mut after = |bytes: &[u8]| {
        feed(&mut decoder, bytes, &mut messages).unwrap();
        decoder.unfinished_message()
    };
    assert_eq!(after(b""), None);
    assert_eq!(after(&frame(OpCode::Text, true, b"whole")), None);

    let first = after(&frame(OpCode::Text, false, b"a"));
    assert!(first.is_some());
    for drip in [
        frame(OpCode::Continuation, false, b""),
        frame(OpCode::Pong, true, b"not progress"),
        frame(OpCode::Continuation, false, b"b"),
        frame(OpCode::Ping, true, b""),
    ] {
        assert_eq!(after(&drip[..1]), first);
        assert_eq!(after(&drip[1..]), first);
    }

    let finish_and_start = [
        frame(OpCode::Continuation, true, b""),
        frame(OpCode::Text, false, b"c"),
    ]
    .concat();
    let second = after(&finish_and_start);
    assert!(second.is_some());
    assert_ne!(second, first);
    assert_eq!(after(&frame(OpCode::Continuation, true, b"")), None);

    let ping = frame(OpCode::Ping, true, b"");
    let third = after(&ping[..3]);
    let fourth = after(&[&ping[3..], &ping[..3]].concat());
    assert!(third.is_some() && fourth.is_some());
    assert_ne!(third, fourth);
}

#[test]
fn control_replies_echo_the_payload() {
    let mut out = Vec::new();
    encode_pong(&mut out, b"payload").unwrap();
    encode_close(&mut out, Some((CloseCode::POLICY_VIOLATION, "理由")));
    assert_eq!(
        decode(CLIENT, &out),
        (
            vec![
                Owned::Pong(b"payload".into()),
                Owned::Close(Some((CloseCode::POLICY_VIOLATION, "理由".into()))),
            ],
            None
        )
    );
}
