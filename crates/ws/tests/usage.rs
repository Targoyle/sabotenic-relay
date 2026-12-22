use sabotenic_ws::{
    CloseCode, Decoder, DecoderConfig, Message, OpCode, Role, client, encode_close, encode_header,
    encode_pong, encode_text,
};

fn echo_until_closed(decoder: &mut Decoder, mut input: &mut [u8], out: &mut Vec<u8>) -> bool {
    loop {
        match decoder.decode(&mut input) {
            Ok(None) => return true,
            Ok(Some(Message::Text(text))) => encode_text(out, text),
            Ok(Some(Message::Ping(payload))) => {
                let _ = encode_pong(out, payload);
            }
            Ok(Some(Message::Pong(_))) => {}
            Ok(Some(Message::Close(close))) => {
                encode_close(out, close.map(|close| (close.code, "")));
                return false;
            }
            Ok(Some(Message::Binary(_) | Message::Compressed { .. })) => {
                encode_close(out, Some((CloseCode::UNSUPPORTED_DATA, "text only")));
                return false;
            }
            Err(error) => {
                encode_close(out, Some((error.close_code(), "")));
                return false;
            }
        }
    }
}

#[test]
fn many_connections_share_one_read_buffer() {
    let mut read_buffer = [0u8; 64];
    let mut connections: Vec<(Decoder, Vec<u8>)> = (0..3).map(|_| Default::default()).collect();
    let mut received = Vec::new();
    client::encode_text(&mut received, "hello", [1, 2, 3, 4]);

    for chunk in received.chunks(7) {
        for (decoder, out) in &mut connections {
            let arrived = &mut read_buffer[..chunk.len()];
            arrived.copy_from_slice(chunk);
            assert!(echo_until_closed(decoder, arrived, out));
        }
    }
    for (decoder, out) in &connections {
        assert_eq!(out, b"\x81\x05hello");
        assert_eq!(decoder.heap_bytes(), 0);
    }
}

#[test]
fn a_violation_is_answered_with_its_close_code() {
    let mut out = Vec::new();
    let mut unmasked = *b"\x81\x01a";
    assert!(!echo_until_closed(
        &mut Decoder::default(),
        &mut unmasked,
        &mut out
    ));
    assert_eq!(out, b"\x88\x02\x03\xea");
}

#[test]
fn one_event_body_is_shared_between_subscriptions() {
    let event = r#"{"id":"00","content":"あ"}"#;
    for subscription in ["a", "b"] {
        let before = format!(r#"["EVENT","{subscription}","#);
        let after = "]";
        let len = before.len() + event.len() + after.len();
        let header = encode_header(OpCode::Text, len, true);
        let mut written_at_once = [
            &*header,
            before.as_bytes(),
            event.as_bytes(),
            after.as_bytes(),
        ]
        .concat();

        let mut decoder = Decoder::new(DecoderConfig {
            role: Role::Client,
            ..DecoderConfig::default()
        });
        let expected = format!(r#"["EVENT","{subscription}",{event}]"#);
        assert_eq!(
            decoder.decode(&mut written_at_once.as_mut_slice()),
            Ok(Some(Message::Text(&expected)))
        );
    }
}
