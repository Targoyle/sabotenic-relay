use sabotenic_ws::{
    CloseCode, Decoder, DecoderConfig, MAX_CONTROL_PAYLOAD, Message, ProtocolError,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Owned {
    Text(String),
    Binary(Vec<u8>),
    Compressed(bool, Vec<u8>),
    Ping(Vec<u8>),
    Pong(Vec<u8>),
    Close(Option<(CloseCode, String)>),
}

impl From<Message<'_>> for Owned {
    fn from(message: Message<'_>) -> Self {
        match message {
            Message::Text(text) => Self::Text(text.to_owned()),
            Message::Binary(data) => Self::Binary(data.to_vec()),
            Message::Compressed { text, data } => Self::Compressed(text, data.to_vec()),
            Message::Ping(data) => Self::Ping(data.to_vec()),
            Message::Pong(data) => Self::Pong(data.to_vec()),
            Message::Close(close) => {
                Self::Close(close.map(|close| (close.code, close.reason.to_owned())))
            }
        }
    }
}

pub fn feed(
    decoder: &mut Decoder,
    chunk: &[u8],
    messages: &mut Vec<Owned>,
) -> Result<(), ProtocolError> {
    let mut chunk = chunk.to_vec();
    let mut input = chunk.as_mut_slice();
    let result = loop {
        match decoder.decode(&mut input) {
            Ok(Some(message)) => messages.push(message.into()),
            Ok(None) => break Ok(()),
            Err(error) => {
                assert_eq!(decoder.heap_bytes(), 0, "エラー時は即座にメモリを解放する");
                break Err(error);
            }
        }
    };
    assert!(
        input.is_empty(),
        "メッセージ以外を返したときは入力を読み切っている"
    );
    result
}

pub fn decode_in_chunks(
    config: DecoderConfig,
    mut bytes: &[u8],
    sizes: &[usize],
) -> (Vec<Owned>, Option<ProtocolError>) {
    let mut decoder = Decoder::new(config);
    let mut messages = Vec::new();
    let mut sizes = sizes.iter().cycle();
    while !bytes.is_empty() {
        let size = sizes.next().map_or(bytes.len(), |&size| size.max(1));
        let (chunk, rest) = bytes.split_at(size.min(bytes.len()));
        bytes = rest;
        if let Err(error) = feed(&mut decoder, chunk, &mut messages) {
            return (messages, Some(error));
        }
        assert!(decoder.heap_bytes() <= config.max_message_bytes + MAX_CONTROL_PAYLOAD);
        assert!(!decoder.is_idle() || decoder.heap_bytes() == 0);
        assert_eq!(decoder.is_idle(), decoder.unfinished_message().is_none());
    }
    (messages, None)
}
