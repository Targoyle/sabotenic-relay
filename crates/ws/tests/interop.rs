#[allow(dead_code)]
mod common;

use std::cell::RefCell;
use std::collections::VecDeque;
use std::io::{self, Read, Write};
use std::rc::Rc;

use common::{Owned, feed};
use sabotenic_ws::{
    CloseCode, Decoder, DecoderConfig, FrameHeader, Message, OpCode, Role, client, encode_binary,
    encode_close, encode_pong, encode_text, parse_request, write_response,
};
use tungstenite::handshake::HandshakeError;
use tungstenite::protocol::frame::coding::{CloseCode as PeerCode, Data, OpCode as PeerOpCode};
use tungstenite::protocol::frame::{CloseFrame, Frame};
use tungstenite::protocol::{Role as PeerRole, WebSocket};
use tungstenite::{Error, Message as Peer};

type Queue = Rc<RefCell<VecDeque<u8>>>;

struct Pipe {
    incoming: Queue,
    outgoing: Queue,
}

impl Pipe {
    fn pair() -> (Self, Self) {
        let (a, b) = (Queue::default(), Queue::default());
        let left = Self {
            incoming: a.clone(),
            outgoing: b.clone(),
        };
        let right = Self {
            incoming: b,
            outgoing: a,
        };
        (left, right)
    }

    fn receive(&self, max: usize) -> Vec<u8> {
        let mut incoming = self.incoming.borrow_mut();
        let len = max.min(incoming.len());
        incoming.drain(..len).collect()
    }
}

impl Read for Pipe {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let bytes = self.receive(buf.len());
        let peer_is_open = Rc::strong_count(&self.incoming) > 1;
        if bytes.is_empty() && peer_is_open {
            return Err(io::ErrorKind::WouldBlock.into());
        }
        buf[..bytes.len()].copy_from_slice(&bytes);
        Ok(bytes.len())
    }
}

impl Write for Pipe {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.outgoing.borrow_mut().extend(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

struct EchoServer {
    pipe: Pipe,
    read_size: usize,
    head: Vec<u8>,
    decoder: Option<Decoder>,
    received: Vec<Owned>,
}

impl EchoServer {
    fn new(pipe: Pipe, read_size: usize) -> Self {
        Self {
            pipe,
            read_size,
            head: Vec::new(),
            decoder: None,
            received: Vec::new(),
        }
    }

    fn run(&mut self) {
        loop {
            let mut chunk = self.pipe.receive(self.read_size);
            if chunk.is_empty() {
                return;
            }
            let mut out = Vec::new();
            if self.decoder.is_none() {
                self.head.extend(chunk);
                let rest = match parse_request(&self.head, 8192).unwrap() {
                    None => continue,
                    Some(request) => match request.upgrade() {
                        Ok(Some(upgrade)) => {
                            upgrade.write_response(&mut out, &[]).unwrap();
                            self.head[request.head_len()..].to_vec()
                        }
                        Ok(None) => panic!("アップグレードリクエストを期待した"),
                        Err(error) => {
                            write_response(&mut out, error.status(), error.headers(), b"").unwrap();
                            self.pipe.write_all(&out).unwrap();
                            return;
                        }
                    },
                };
                self.decoder = Some(Decoder::default());
                chunk = rest;
            }
            let decoder = self.decoder.as_mut().unwrap();
            let mut input = chunk.as_mut_slice();
            while let Some(message) = decoder.decode(&mut input).unwrap() {
                match message {
                    Message::Text(text) => encode_text(&mut out, text),
                    Message::Binary(data) => encode_binary(&mut out, data),
                    Message::Ping(data) => encode_pong(&mut out, data).unwrap(),
                    Message::Close(close) => {
                        encode_close(&mut out, close.map(|close| (close.code, close.reason)));
                    }
                    Message::Pong(_) | Message::Compressed { .. } => {}
                }
                self.received.push(message.into());
            }
            self.pipe.write_all(&out).unwrap();
        }
    }
}

fn connect(read_size: usize) -> (WebSocket<Pipe>, EchoServer) {
    let (client_pipe, server_pipe) = Pipe::pair();
    let mut server = EchoServer::new(server_pipe, read_size);
    let Err(HandshakeError::Interrupted(pending)) =
        tungstenite::client("ws://relay.example/path?q=1", client_pipe)
    else {
        panic!("応答到着前のためハンドシェイクが中断されるはず");
    };
    server.run();
    let (socket, response) = pending.handshake().unwrap();
    assert_eq!(response.status(), 101);
    (socket, server)
}

#[test]
fn tungstenite_client_talks_to_our_server() {
    for read_size in [1, 7, 1000, 1 << 20] {
        let (mut socket, mut server) = connect(read_size);

        let messages = [
            Peer::text(""),
            Peer::text("こんにちは"),
            Peer::binary(vec![0; 125]),
            Peer::binary(vec![1; 126]),
            Peer::binary(vec![2; 65535]),
            Peer::binary(vec![3; 65536]),
        ];
        for message in &messages {
            socket.send(message.clone()).unwrap();
        }
        server.run();
        for message in &messages {
            assert_eq!(&socket.read().unwrap(), message);
        }

        socket.send(Peer::Ping(vec![9; 125].into())).unwrap();
        server.run();
        assert_eq!(socket.read().unwrap(), Peer::Pong(vec![9; 125].into()));

        let fragment = |data: &[u8], kind, fin| {
            Peer::Frame(Frame::message(data.to_vec(), PeerOpCode::Data(kind), fin))
        };
        socket.send(fragment(b"\xe3", Data::Text, false)).unwrap();
        socket.send(Peer::Ping(b"mid"[..].into())).unwrap();
        socket
            .send(fragment(b"\x81", Data::Continue, false))
            .unwrap();
        socket
            .send(fragment(b"\x82", Data::Continue, true))
            .unwrap();
        server.run();
        assert_eq!(socket.read().unwrap(), Peer::Pong(b"mid"[..].into()));
        assert_eq!(socket.read().unwrap(), Peer::text("あ"));

        let close = CloseFrame {
            code: PeerCode::Away,
            reason: "bye".into(),
        };
        socket.close(Some(close.clone())).unwrap();
        server.run();
        assert_eq!(socket.read().unwrap(), Peer::Close(Some(close)));
        assert_eq!(
            server.received.last(),
            Some(&Owned::Close(Some((CloseCode::GOING_AWAY, "bye".into()))))
        );
        drop(server);
        assert!(matches!(socket.read(), Err(Error::ConnectionClosed)));
    }
}

#[test]
fn tungstenite_client_reads_our_rejection() {
    let (client_pipe, server_pipe) = Pipe::pair();
    let mut server = EchoServer::new(server_pipe, 1000);
    let request = b"GET / HTTP/1.1\r\nHost: a\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\
        Sec-WebSocket-Version: 12\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\r\n";
    let Err(HandshakeError::Interrupted(pending)) =
        tungstenite::client("ws://relay.example/", client_pipe)
    else {
        panic!("応答到着前のためハンドシェイクが中断されるはず");
    };
    server.pipe.incoming.borrow_mut().clear();
    server.pipe.incoming.borrow_mut().extend(request);
    server.run();
    let Err(HandshakeError::Failure(Error::Http(response))) = pending.handshake() else {
        panic!("HTTP エラー応答として解釈できるはず");
    };
    assert_eq!(response.status(), 426);
    assert_eq!(response.headers()["sec-websocket-version"], "13");
}

#[test]
fn our_client_side_talks_to_tungstenite_server() {
    let key = [0x12, 0x34, 0x56, 0x78];
    let (mut ours, theirs) = Pipe::pair();
    let mut socket = WebSocket::from_raw_socket(theirs, PeerRole::Server, None);

    let mut out = Vec::new();
    client::encode_text(&mut out, "こんにちは", key);
    client::encode_binary(&mut out, &[5; 70_000], key);
    client::encode_ping(&mut out, b"p", key).unwrap();
    for (opcode, fin, data) in [
        (OpCode::Text, false, "frag"),
        (OpCode::Continuation, true, "ment"),
    ] {
        FrameHeader {
            fin,
            mask: Some(key),
            ..FrameHeader::new(opcode)
        }
        .write_frame(&mut out, data.as_bytes());
    }
    client::encode_close(&mut out, Some((CloseCode::NORMAL, "done")), key);
    ours.write_all(&out).unwrap();

    assert_eq!(socket.read().unwrap(), Peer::text("こんにちは"));
    socket.send(Peer::text("返事")).unwrap();
    assert_eq!(socket.read().unwrap(), Peer::binary(vec![5; 70_000]));
    assert_eq!(socket.read().unwrap(), Peer::Ping(b"p"[..].into()));
    assert_eq!(socket.read().unwrap(), Peer::text("fragment"));
    let close = CloseFrame {
        code: PeerCode::Normal,
        reason: "done".into(),
    };
    assert_eq!(socket.read().unwrap(), Peer::Close(Some(close)));
    assert!(matches!(socket.read(), Err(Error::ConnectionClosed)));

    let mut decoder = Decoder::new(DecoderConfig {
        role: Role::Client,
        ..DecoderConfig::default()
    });
    let mut received = Vec::new();
    feed(&mut decoder, &ours.receive(usize::MAX), &mut received).unwrap();
    assert_eq!(
        received,
        [
            Owned::Text("返事".into()),
            Owned::Pong(b"p".into()),
            Owned::Close(Some((CloseCode::NORMAL, "done".into()))),
        ]
    );
}
