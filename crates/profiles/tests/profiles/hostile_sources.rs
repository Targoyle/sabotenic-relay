use std::io::{ErrorKind, Read, Write};
use std::net::TcpStream;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use sabotenic_profiles::excerpt::excerpt;
use sabotenic_profiles::source::{Answer, SourceClient, SourceError};
use sabotenic_proto::{Event, Id, Pubkey};
use tungstenite::{Error, Message};

use crate::common::{
    FakeSource, PATIENCE, client_trusting_test_authority, event_message, has_nothing_more, json_of,
    key, next, profile, pubkeys, send,
};

const MAX_MESSAGE_BYTES: usize = 4096;
const SHORT: Duration = Duration::from_millis(400);
const END: &str = r#"["EOSE","profiles"]"#;

fn client(timeout: Duration) -> SourceClient {
    SourceClient::new(client_trusting_test_authority(), timeout, MAX_MESSAGE_BYTES)
}

fn ask(source: &FakeSource, authors: &[Pubkey]) -> Answer {
    client(PATIENCE).ask(&source.url(), authors)
}

fn ids(answer: &Answer) -> Vec<Id> {
    answer.profiles.iter().map(|profile| profile.id).collect()
}

fn assert_cut_off_by_deadline(source: &FakeSource) -> Answer {
    let started = Instant::now();
    let answer = client(SHORT).ask(&source.url(), &pubkeys([1]));
    let elapsed = started.elapsed();
    let error = answer.result.as_ref().unwrap_err();
    assert!(error.to_string().contains("time limit"), "{error}");
    assert!(elapsed >= SHORT, "{elapsed:?}");
    assert!(elapsed < PATIENCE / 4, "{elapsed:?}");
    answer
}

fn drip(stream: &mut impl Write, bytes: &[u8]) {
    for byte in bytes.iter().cycle() {
        if stream
            .write_all(&[*byte])
            .and_then(|()| stream.flush())
            .is_err()
        {
            return;
        }
        thread::sleep(Duration::from_millis(5));
    }
}

fn read_request_head(stream: &mut impl Read) {
    let mut head = Vec::new();
    let mut byte = [0];
    while !head.ends_with(b"\r\n\r\n") {
        stream.read_exact(&mut byte).unwrap();
        head.push(byte[0]);
    }
}

#[test]
fn 使えないイベントと壊れたメッセージを読み飛ばし_正しいプロフィールだけを受け取る() {
    let genuine = profile(1, 10, "{}");
    let expected = genuine.id;
    let source = FakeSource::start(move |socket, _| {
        let mut forged = profile(1, 20, "{}");
        forged.sig[5] ^= 1;
        let renamed = Event {
            pubkey: key(1).pubkey(),
            ..profile(9, 30, "{}")
        };
        for event in [
            profile(9, 10, "{}"),
            key(1).sign_event(40, 1, vec![], "note"),
            forged,
            renamed,
        ] {
            send(socket, &event_message(&json_of(&event)));
        }
        for text in [
            "",
            "{",
            "[]",
            r#"["EVENT","profiles"]"#,
            r#"["EVENT","profiles",{}]"#,
            r#"["EVENT","profiles",{"id":1}]"#,
            r#"["EVENT","profiles",[[[["#,
            r#"["NOTICE","\u001b[31mred"]"#,
            r#"["AUTH","challenge"]"#,
            r#"["UNKNOWN"]"#,
            r#"["EOSE","another"]"#,
            r#"["CLOSED","another","error: x"]"#,
        ] {
            send(socket, text);
        }
        let _ = socket.send(Message::binary(vec![0xff; 100]));
        let _ = socket.send(Message::Ping(vec![1].into()));
        let another = format!(r#"["EVENT","another",{}]"#, json_of(&profile(2, 1, "{}")));
        send(socket, &another);
        send(socket, &event_message(&json_of(&genuine)));
        send(socket, END);
    });
    let answer = ask(&source, &pubkeys([1, 2]));
    answer.result.as_ref().unwrap();
    assert_eq!(ids(&answer), [expected]);
}

#[test]
fn 大きすぎるメッセージが届いたら失敗とし_それまでに届いた分は使う() {
    let first = profile(1, 10, "{}");
    let expected = first.id;
    let source = FakeSource::start(move |socket, _| {
        send(socket, &event_message(&json_of(&first)));
        let large = profile(2, 10, &"a".repeat(MAX_MESSAGE_BYTES));
        send(socket, &event_message(&json_of(&large)));
        send(socket, END);
    });
    let answer = ask(&source, &pubkeys([1, 2]));
    let Err(SourceError::WebSocket(error)) = &answer.result else {
        panic!("{:?}", answer.result);
    };
    assert!(matches!(**error, Error::Capacity(_)), "{error}");
    assert_eq!(ids(&answer), [expected]);
}

#[test]
fn 分割して送られたメッセージも_合計の大きさで制限する() {
    let source = FakeSource::encrypted(|stream| {
        let mut socket = tungstenite::accept(stream).unwrap();
        socket.read().unwrap();
        let stream = socket.get_mut();
        let mut frame = vec![0x01, 126, 0x04, 0x00];
        frame.extend_from_slice(&[b'a'; 1024]);
        while stream
            .write_all(&frame)
            .and_then(|()| stream.flush())
            .is_ok()
        {
            frame[0] = 0x00;
        }
    });
    let answer = ask(&source, &pubkeys([1]));
    assert!(matches!(answer.result, Err(SourceError::WebSocket(_))));
}

#[test]
fn 終わりを知らせない取り込み元は期限で打ち切り_届いた分は使う() {
    let first = profile(1, 10, "{}");
    let expected = first.id;
    let source = FakeSource::start(move |socket, _| {
        send(socket, &event_message(&json_of(&first)));
    });
    assert_eq!(ids(&assert_cut_off_by_deadline(&source)), [expected]);
}

#[test]
fn 接続だけして応答しない取り込み元は期限で打ち切る() {
    let source = FakeSource::raw(|mut stream| {
        let _ = stream.read_to_end(&mut Vec::new());
    });
    assert_cut_off_by_deadline(&source);
}

#[test]
fn 少しずつ送り続ける取り込み元は_どの段階でも期限で打ち切る() {
    let during_tls = FakeSource::raw(|mut stream: TcpStream| {
        let _ = stream.write_all(&[0x16, 0x03, 0x03, 0x40, 0x00]);
        drip(&mut stream, &[2, 0, 0x3f, 0xfc]);
    });
    assert_cut_off_by_deadline(&during_tls);

    let during_upgrade = FakeSource::encrypted(|mut stream| {
        read_request_head(&mut stream);
        let _ = stream.write_all(b"HTTP/1.1 101 Switching Protocols\r\nx-a: ");
        for _ in 0..50 {
            if stream
                .write_all(b"a")
                .and_then(|()| stream.flush())
                .is_err()
            {
                return;
            }
            thread::sleep(Duration::from_millis(20));
        }
    });
    assert_cut_off_by_deadline(&during_upgrade);

    let during_message = FakeSource::encrypted(|stream| {
        let mut socket = tungstenite::accept(stream).unwrap();
        socket.read().unwrap();
        let stream = socket.get_mut();
        let _ = stream.write_all(&[0x81, 126, 0x0f, 0xff]);
        drip(stream, b"a");
    });
    assert_cut_off_by_deadline(&during_message);
}

#[test]
fn 途中で切断されたら失敗とする() {
    let abrupt = FakeSource::encrypted(|stream| {
        let mut socket = tungstenite::accept(stream).unwrap();
        socket.read().unwrap();
        let event = event_message(&json_of(&profile(1, 10, "{}")));
        socket.send(Message::text(event)).unwrap();
    });
    let answer = ask(&abrupt, &pubkeys([1, 2]));
    assert!(matches!(answer.result, Err(SourceError::WebSocket(_))));
    assert_eq!(ids(&answer), [profile(1, 10, "{}").id]);

    let polite = FakeSource::start(|socket, _| {
        let _ = socket.close(None);
    });
    let answer = ask(&polite, &pubkeys([1]));
    assert!(matches!(answer.result, Err(SourceError::Disconnected)));
}

#[test]
fn メッセージを送り続ける取り込み元は件数で打ち切る() {
    let events = FakeSource::start(|socket, _| {
        for created_at in 0.. {
            let event = event_message(&json_of(&profile(1, created_at, "{}")));
            if socket.send(Message::text(event)).is_err() {
                return;
            }
        }
    });
    let answer = ask(&events, &pubkeys([1]));
    let Err(SourceError::TooManyMessages(max)) = answer.result else {
        panic!("{:?}", answer.result);
    };
    assert_eq!(answer.profiles[0].created_at, max as u64 - 1);

    let pings = FakeSource::start(
        |socket, _| {
            while socket.send(Message::Ping(vec![0; 100].into())).is_ok() {}
        },
    );
    let answer = ask(&pings, &pubkeys([1]));
    assert!(answer.result.is_err());
}

#[test]
fn 購読を閉じられたら失敗とし_理由は無害な文字列にして記録できる() {
    let source = FakeSource::start(|socket, _| {
        let reason = "x".repeat(1000);
        let text = format!(r#"["CLOSED","profiles","auth-required:\n\u001b[31m{reason}"]"#);
        send(socket, &text);
    });
    let answer = ask(&source, &pubkeys([1]));
    let error = answer.result.unwrap_err();
    assert!(matches!(error, SourceError::Closed(_)), "{error:?}");
    let logged = excerpt(error);
    assert!(
        logged.contains(r": auth-required:\n\u{1b}[31mxxx"),
        "{logged}"
    );
    assert!(logged.len() < 300);
}

#[test]
fn リダイレクトには従わない() {
    let destination = FakeSource::answering(vec![profile(1, 10, "{}")]);
    let location = destination.url_text();
    let source = FakeSource::encrypted(move |mut stream| {
        read_request_head(&mut stream);
        let response =
            format!("HTTP/1.1 302 Found\r\nlocation: {location}\r\ncontent-length: 0\r\n\r\n");
        let _ = stream.write_all(response.as_bytes());
        let _ = stream.flush();
        let _ = stream.read(&mut [0; 1]);
    });
    let answer = ask(&source, &pubkeys([1]));
    let Err(SourceError::WebSocket(error)) = answer.result else {
        panic!("{:?}", answer.result);
    };
    assert!(matches!(*error, Error::Http(_)), "{error}");
    assert!(has_nothing_more(&destination.requests));
}

#[test]
fn 証明書の発行元か名前を確認できない取り込み元には問い合わせを送らない() {
    for source in [
        FakeSource::with_unknown_authority(),
        FakeSource::with_another_name(),
    ] {
        let answer = ask(&source, &pubkeys([1]));
        let Err(SourceError::WebSocket(error)) = answer.result else {
            panic!("{:?}", answer.result);
        };
        assert!(error.to_string().contains("certificate"), "{error}");
        assert!(has_nothing_more(&source.requests));
    }
}

#[test]
fn ホスト名でも_ip_アドレスでも_証明書を確認して接続する() {
    let source = FakeSource::answering(vec![profile(1, 10, "{}")]);
    for url in [source.url(), source.url_by_address()] {
        let answer = client(PATIENCE).ask(&url, &pubkeys([1]));
        answer.result.as_ref().unwrap();
        assert_eq!(answer.profiles.len(), 1);
        assert_eq!(next(&source.requests), pubkeys([1]));
    }
}

#[test]
fn 待ち受けていない取り込み元は接続の失敗とする() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    let url = format!("wss://127.0.0.1:{port}/").try_into().unwrap();
    let answer = client(PATIENCE).ask(&url, &pubkeys([1]));
    let Err(SourceError::Connect(error)) = answer.result else {
        panic!("{:?}", answer.result);
    };
    assert_eq!(error.kind(), ErrorKind::ConnectionRefused);
}

#[test]
fn 受け取り終えたら_購読を閉じてから接続を閉じる() {
    let (sender, received) = mpsc::channel();
    let source = FakeSource::start(move |socket, _| {
        send(socket, END);
        for _ in 0..2 {
            let _ = sender.send(socket.read().unwrap());
        }
    });
    ask(&source, &pubkeys([1])).result.unwrap();
    assert_eq!(next(&received), Message::text(r#"["CLOSE","profiles"]"#));
    assert!(matches!(next(&received), Message::Close(_)));
}
