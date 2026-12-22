# sabotenic-ws

WebSocket（RFC 6455）の符号化と復号。
入出力もランタイムも時計も持たない。
受け取ったバイト列を渡すとメッセージが出てきて、送りたいメッセージを渡すとバイト列が出てくる。
リレー全体の設計は `docs/architecture.md` にある。

## 流れ

1. `parse_request` で HTTP のリクエストの先頭を読む。
2. `Request::upgrade` で、WebSocket のアップグレードかどうかを調べる。
   アップグレードなら `Upgrade::write_response` で応じ、ふつうの HTTP の要求なら `write_response` で答える。
3. 接続ごとに `Decoder` を 1 つ作り、届いたバイト列を `Decoder::decode` に渡して `Message` を受け取る。
4. `encode_text` などで、送るフレームを作る。
   同じ本文を多くの接続へ送るときは、`encode_header` でヘッダーだけを作る。

## 公開 API

### HTTP のリクエスト

| 名前 | 内容 |
| ---- | ---- |
| `parse_request(buf: &[u8], max_head_bytes: usize) -> Result<Option<Request<'_>>, RequestError>` | 先頭を読む。足りなければ `None` |
| `DEFAULT_MAX_HEAD_BYTES`、`MAX_HEADERS` | 先頭の大きさの既定の上限（8 KiB）と、ヘッダーの数の上限（64） |
| `Request::head_len()` | 先頭の長さ（空行まで）。`buf` のここから先は、本文かフレーム |
| `Request::method()`、`target()`、`path()`、`query()`、`minor_version()` | 要求の行の中身 |
| `Request::header(name)` | 名前の一致する最初の値 |
| `Request::unique_header(name) -> SingleHeader<'_>` | 「無い」（`Missing`）、「1 つ」（`One(値)`）、「重複」（`Duplicate`）を区別して返す |
| `Request::header_values(name)` | 名前の一致する値を、届いた順にすべて返す |
| `Request::headers()` | すべてのヘッダーを、届いた順に返す |
| `Request::host()`、`origin()`、`user_agent()` | `header` と同じ引き方 |
| `Request::x_real_ip()`、`cf_connecting_ip()` | `unique_header` と同じ引き方 |
| `Request::last_x_forwarded_for() -> SingleHeader<'_>` | `X-Forwarded-For` の最後の行の、いちばん右の値。`Duplicate` は返さない |
| `Request::accept()`、`x_forwarded_for()`、`forwarded()` | `header_values` と同じ引き方 |
| `Request::accepts(media_type)` | `Accept` にその種類が書かれているか。NIP-11 では `application/nostr+json` を渡す |
| `Request::subprotocols()` | `Sec-WebSocket-Protocol` の申し出を、希望の順に返す |
| `Request::deflate_offers()` | permessage-deflate の申し出（`deflate::DeflateOffer`）を、希望の順に返す |
| `Request::upgrade() -> Result<Option<Upgrade>, UpgradeError>` | アップグレードの判定 |
| `RequestError`、`UpgradeError` の `status()` と `headers()` | 断るときの状態コードとヘッダー。`write_response` にそのまま渡せる |
| `accept_key(key: &[u8]) -> [u8; 28]` | `Sec-WebSocket-Accept` の計算 |

### HTTP の応答

| 名前 | 内容 |
| ---- | ---- |
| `Upgrade::write_response(&self, out: &mut Vec<u8>, headers: &[(&str, &str)]) -> Result<(), ResponseError>` | `101 Switching Protocols` を書き足す |
| `write_response(out, status: u16, headers, body: &[u8]) -> Result<(), ResponseError>` | 応答を書き足す。`Content-Length` は自動で付く |
| `write_response_head(out, status, headers, body_len: usize) -> Result<(), ResponseError>` | 先頭だけを書き足す。HEAD に答えるときや、本文を別に書き込むときに使う |

エラーのときは `out` を変えない。
ヘッダーの名前は token、値は改行を含む制御文字の無いものに限る。
`Content-Length` と `Transfer-Encoding` は渡せない。
`Upgrade::write_response` には、`Upgrade`、`Connection`、`Sec-WebSocket-Accept` も渡せない。
状態コードは 200 から 599 で、204 と 304 には本文を付けられない。

### フレームの復号

| 名前 | 内容 |
| ---- | ---- |
| `DecoderConfig { role, max_message_bytes, accept_rsv1 }` | 既定は、サーバー側、128 KiB、RSV1 は受け付けない |
| `Decoder::new(config)` | 接続を始めたときの状態を作る。確保はしない |
| `Decoder::decode(&mut self, input: &mut &mut [u8]) -> Result<Option<Message<'_>>, ProtocolError>` | `input` の先頭からメッセージを 1 つ取り出し、読んだ分だけ `input` を進める |
| `Decoder::is_idle()` | フレームの途中でもメッセージの途中でもないか |
| `Decoder::unfinished_message() -> Option<u32>` | 完成していないメッセージの番号。無ければ `None`。時間切れの判定に使う |
| `Decoder::heap_bytes()` | 組み立てのために確保しているヒープの大きさ |
| `Message` | `Text(&str)`、`Binary`、`Compressed { text, data }`、`Ping`、`Pong`、`Close(Option<Close>)` |
| `Close { code, reason }`、`CloseCode` | close の本文。`CloseCode` は、フレームに書いてよい値だけを持つ |
| `ProtocolError::close_code()` | 相手に返す close の符号 |

`decode` は、`None` が返るまで同じ `input` で繰り返し呼ぶ。
`None` が返ったときは `input` を読み切っているので、バッファをすぐに使い回してよい。
`None` まで呼ばないと、渡し終えたメッセージの場所が残ったままになる。
`input` の中身は、マスクを外すために書き換える。
区切り方は自由で、1 バイトずつ渡しても、まとめて渡しても、出てくるものは同じになる。

close を受け取ったあとは、届いたものを捨てて `None` を返す。
エラーを返したあとは、何を渡しても同じエラーを返す。
エラーか close のあとは、その接続の `Decoder` を捨てる。
もう使い道が無く、close の送信を待っている間も持ち続けると、その分のメモリが残るためである。

### フレームの符号化

| 名前 | 内容 |
| ---- | ---- |
| `encode_header(opcode, payload_len, fin) -> HeaderBytes` | ヘッダーだけを作る。最大 10 バイトで、`&[u8]` として使える |
| `encode_text(out, &str)`、`encode_binary(out, &[u8])` | 1 フレームのメッセージを書き足す |
| `encode_ping(out, &[u8])`、`encode_pong(out, &[u8])` | 125 バイトを超えたら `ControlTooLong` を返し、何も書かない |
| `encode_close(out, Option<(CloseCode, &str)>)` | 理由が 123 バイトを超えたら、文字の境目で切り捨てる |
| `FrameHeader { opcode, fin, rsv1, mask }` の `encode(payload_len)` と `write_frame(out, payload)` | 分割、RSV1、マスクを指定する。制御フレームの長さと FIN は検査しない |
| `client::encode_text` など | クライアントとして送るもの。引数の最後にマスクの鍵を渡す |
| `apply_mask(data, key)` | マスクを掛ける。もう一度掛けると元に戻る |

マスクの鍵は呼び出し側が渡す。
RFC 6455 の 5.3 は、鍵をフレームごとに予測できない値にするよう求めている。

配信では、イベントの JSON を 1 つだけ持ち、購読ごとに前後だけを変えて送る。

```rust
let before = format!(r#"["EVENT","{subscription}","#);
let len = before.len() + event.len() + 1;
let header = encode_header(OpCode::Text, len, true);
let parts: [&[u8]; 4] = [&header, before.as_bytes(), event, b"]"];
```

`parts` を `writev` などでまとめて書き込む。

## tokio で 1 本の接続を扱う例

読み取り用のバッファは、ワーカーに 1 つだけ置いて、すべての接続で使い回す。
バッファを借りている間は `await` しない。
`Request` は 2 KiB ほどあるので、`await` をまたいで持たない。

```rust
thread_local! {
    static READ_BUFFER: RefCell<Vec<u8>> = RefCell::new(vec![0; 64 * 1024]);
}

enum Next {
    ReadMore,
    Open,
    Close,
}

async fn serve(mut stream: TcpStream, client_ip_header: &str) -> io::Result<()> {
    let mut out = Vec::new();
    let mut head = Vec::new();
    loop {
        if stream.read_buf(&mut head).await? == 0 {
            return Ok(());
        }
        match on_head(&mut head, client_ip_header, &mut out) {
            Next::ReadMore => {}
            Next::Open => break,
            Next::Close => return stream.write_all(&out).await,
        }
    }

    let mut decoder = Decoder::default();
    let mut open = on_read(&mut decoder, &mut head, &mut out);
    drop(head);
    while open {
        stream.write_all(&out).await?;
        out = Vec::new();
        stream.readable().await?;
        open = READ_BUFFER.with_borrow_mut(|buffer| match stream.try_read(buffer) {
            Ok(len) => Ok(len > 0 && on_read(&mut decoder, &mut buffer[..len], &mut out)),
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => Ok(true),
            Err(error) => Err(error),
        })?;
    }
    drop(decoder);
    stream.write_all(&out).await
}

fn on_read(decoder: &mut Decoder, mut input: &mut [u8], out: &mut Vec<u8>) -> bool {
    loop {
        let close = match decoder.decode(&mut input) {
            Ok(None) => return true,
            Ok(Some(Message::Text(text))) => {
                encode_text(out, text);
                continue;
            }
            Ok(Some(Message::Ping(payload))) => {
                let _ = encode_pong(out, payload);
                continue;
            }
            Ok(Some(Message::Pong(_))) => continue,
            Ok(Some(Message::Close(close))) => close.map(|close| (close.code, "")),
            Ok(Some(Message::Binary(_) | Message::Compressed { .. })) => {
                Some((CloseCode::UNSUPPORTED_DATA, "text only"))
            }
            Err(error) => Some((error.close_code(), "")),
        };
        encode_close(out, close);
        return false;
    }
}
```

`encode_pong` の結果を捨てているのは、受け取った ping のペイロードが必ず 125 バイト以下で、失敗しないためである。
この例には、時間切れ、書き込みの詰まり、接続の数の制限が無い。
それらはリレー本体で足す。

### リクエストへの答え方

`on_head` は次のように書く。
同じコードを `tests/usage.rs` に置いて、動きを確認している。

```rust
const CLOSE: [(&str, &str); 1] = [("Connection", "close")];

const CORS_AND_CLOSE: [(&str, &str); 4] = [
    ("Access-Control-Allow-Origin", "*"),
    ("Access-Control-Allow-Headers", "*"),
    ("Access-Control-Allow-Methods", "GET, OPTIONS"),
    ("Connection", "close"),
];

fn on_head(head: &mut Vec<u8>, client_ip_header: &str, out: &mut Vec<u8>) -> Next {
    let (next, head_len, written) = match parse_request(head, DEFAULT_MAX_HEAD_BYTES) {
        Ok(None) => return Next::ReadMore,
        Ok(Some(request)) => {
            let (next, written) = respond(&request, client_ip_header, out);
            (next, request.head_len(), written)
        }
        Err(error) => {
            let written = write_response(out, error.status(), error.headers(), b"");
            (Next::Close, 0, written)
        }
    };
    head.drain(..head_len);
    if written.is_ok() { next } else { Next::Close }
}

fn respond(
    request: &Request<'_>,
    client_ip_header: &str,
    out: &mut Vec<u8>,
) -> (Next, Result<(), ResponseError>) {
    let Some(_client) = client_address(request, client_ip_header) else {
        return (Next::Close, write_response(out, 400, &CLOSE, b""));
    };
    if request.path() != "/" {
        return (Next::Close, write_response(out, 404, &CLOSE, b""));
    }
    match request.upgrade() {
        Ok(Some(upgrade)) => (Next::Open, upgrade.write_response(out, &[])),
        Ok(None) => (Next::Close, respond_to_plain_http(request, out)),
        Err(error) => {
            let written = write_response(out, error.status(), error.headers(), b"");
            (Next::Close, written)
        }
    }
}

fn respond_to_plain_http(request: &Request<'_>, out: &mut Vec<u8>) -> Result<(), ResponseError> {
    match request.method() {
        "OPTIONS" => write_response(out, 204, &CORS_AND_CLOSE, b""),
        "GET" if request.accepts("application/nostr+json") => {
            let content_type = [("Content-Type", "application/nostr+json")];
            let headers = [&content_type[..], &CORS_AND_CLOSE].concat();
            write_response(out, 200, &headers, br#"{"name":"example"}"#)
        }
        _ => write_response(out, 404, &CLOSE, b""),
    }
}

fn client_address(request: &Request<'_>, header: &str) -> Option<IpAddr> {
    let value = match header {
        "x-forwarded-for" => request.last_x_forwarded_for(),
        _ => request.unique_header(header),
    };
    match value {
        SingleHeader::One(value) => std::str::from_utf8(value).ok()?.parse().ok(),
        SingleHeader::Missing | SingleHeader::Duplicate => None,
    }
}
```

- **接続元**：直接の接続元が信用する前段のときだけ、`client_address` を呼ぶ。
  `None` が返ったら、400 で断る。
  信用する前段から来て、値が 1 つに決まらない要求を、前段のアドレスで数えてはいけない（「前段が付けるヘッダー」）。
- **パス**：接続を受けるのは `/` だけにし、ほかは 404 で断る（NIP-01）。
  `path` は `?` より前だけを返すので、`?` 以降は判定に入らない。
  `http://` などで始まる形の要求でも、ホストを除いたパスを返す。
- **NIP-11**：CORS の 3 つのヘッダーを付ける（NIP-11 の MUST）。
  `Access-Control-Allow-Headers` と `Access-Control-Allow-Methods` は、ブラウザーが本来の要求の前に送る `OPTIONS` への答えで読まれる。
  そのため、`OPTIONS` にも同じヘッダーで答える。

### 接続の閉じ方

- アップグレード以外の要求に答えたら、必ず接続を閉じる。
  このクレートは本文を読まない。
  閉じずに続きを読むと、本文を次の要求として読むことになり、前段とリレーで要求の区切りが食い違う。
  `RequestError` と `UpgradeError` の `headers()` は、`Connection: close` を含む。
  自分で組み立てる応答にも付ける。
- close を返したら、サーバーから先に接続を切る（RFC 6455 の 7.1.1）。
  クライアントには、サーバーが切るまで待つものがある。

### 時間切れ

時計はこのクレートに無いので、時間は呼び出し側で測る。
次の 3 つに上限を置く。

- **リクエストの先頭**：接続してから、`parse_request` が `None` 以外を返すまで。
- **何も届かない時間**：ping を送り、決めた時間のあいだ 1 バイトも届かなければ閉じる。
- **メッセージが 1 つも完成しない時間**：上の 2 つでは、次の接続を切れない。
  FIN の無いフレームで上限の近くまで貯めさせ、あとは空の続きのフレームや pong だけを送り続ける接続である。
  バイトは届き続けるので、何も届かない時間には当たらない。

3 つ目は `unfinished_message` で判定する。
返る番号は、メッセージが完成するたびに変わる。
途中に挟まった ping や pong、空の続きのフレームでは変わらない。
決めた間隔（ping を送る間隔など）ごとに次の判定をして、真なら閉じる。

```rust
#[derive(Default)]
struct StallCheck {
    seen_last_time: Option<u32>,
}

impl StallCheck {
    fn is_stalled(&mut self, decoder: &Decoder) -> bool {
        let seen = decoder.unfinished_message();
        let stalled = seen.is_some() && seen == self.seen_last_time;
        self.seen_last_time = seen;
        stalled
    }
}
```

続けて 2 回同じ番号が見えたら、少なくとも 1 間隔のあいだ、同じメッセージが完成していない。
切るまでの時間は、間隔の 1 倍から 2 倍になる。
間隔は、回線の遅い相手でも `max_message_bytes` の大きさのメッセージを送り切れる長さにする。
`is_idle` だけでは、同じメッセージが止まっているのか、見るたびに別のメッセージの途中なのかを区別できない。
閉じる符号は 1008（`CloseCode::POLICY_VIOLATION`）を使う。
close かエラーのあとは番号が変わらないので、`Decoder` を残していても、閉じ終わらない接続を同じ判定で見つけられる。

## メモリの持ち方

読み取り用のバッファは `Decoder` に持たせず、呼び出し側が 1 つだけ持つ。

- 1 回の読み取りに全体が収まったメッセージは、読み取り用のバッファの中でマスクを外し、そのまま借用して返す。
  確保もコピーもしない。
- 読み取りの区切りにかかったメッセージだけを、`Decoder` の中に貯める。
  貯める場所は、届いた分に応じて倍ずつ広げる。
  これから届きうる量を超えては確保しない。
- メッセージを渡し終えたら、次の `decode` の呼び出しで、貯めた場所を解放する。
- エラーを返すときは、その場ですべて解放する。
  close を返すときは、組み立て途中のメッセージをその場で解放し、残すのは close のペイロード（最大 125 バイト）だけにする。

接続 1 本あたりの見積もりは次のとおり。

| 状態 | `Decoder` の本体 | ヒープ |
| ---- | ---------------- | ------ |
| 何も届いていない | 104 バイト以下 | 0 |
| ヘッダーだけ届いた | 同じ | 0（名乗った長さでは確保しない） |
| メッセージの受信中 | 同じ | 届いた量の 2 倍か 4 KiB の大きいほうまで。ただし、そのメッセージの残りの長さと上限を超えない |
| 分割されたメッセージの受信中 | 同じ | 上と同じ。合計の長さが分からないので、`max_message_bytes` までを上限にする |

分割されたメッセージの間に挟まった制御フレームが読み取りの区切りにかかると、さらに最大 125 バイトを使う。
広げるときは、古い場所と新しい場所が一時的に両方ある。

`Decoder` の中の `message_then_control` は、前半（`message_len` まで）が組み立て中のメッセージで、後半が読み取りの区切りにかかった制御フレームである。
1 つの場所を分け合うので、制御フレームのための固定の場所を接続ごとに持たずに済む。

`delivered_text` は、`Decoder` の中に貯めた text を渡している間だけ使う。
UTF-8 の検査に通ったものを `String` として持つと、検査が 1 回で済み、誤りのときにその場で解放できる。

## リクエストの検査

先頭が上限を超えると分かった時点で、続きを待たずにエラーにする。
上限の検査は解析の前にするので、上限より先のバイトは読まない。
足りないときは、続きを足して、もう一度はじめから渡す。

HTTP/1.1 の要求に `Host` が無いか、バージョンによらず 2 つ以上あれば、アップグレードでなくても断る（RFC 9112 の 3.2）。
`Host` の値の中身は調べない。
HTTP/1.0 の要求には、`Host` が無くてもよい。

行の終わりは、CRLF のほかに LF だけでもよく、要求の前の空行は読み飛ばす（RFC 9112 の 2.2 が許している）。
単独の CR と、空白で始めて前の行に続けるヘッダーは断る。
緩く読んでも要求の区切りが食い違わないのは、本文を持つアップグレードを断り、ほかの要求には答えたら閉じるためである。

| エラー | 状態コード |
| ------ | ---------- |
| `RequestError::HeadTooLarge`、`TooManyHeaders` | 431 |
| `RequestError::UnsupportedVersion` | 505 |
| `RequestError::Malformed`、`Host` | 400 |
| `UpgradeError::Method` | 405（`Allow: GET`） |
| `UpgradeError::Version`、`MissingUpgrade` | 426（`Sec-WebSocket-Version: 13`、`Upgrade: websocket`） |
| `UpgradeError::HttpVersion`、`MissingConnection`、`Body`、`Key`、`Extensions` | 400 |

アップグレードの条件は RFC 6455 の 4.2.1 に従う。
`Upgrade: websocket` が無くても `Sec-WebSocket-Key` があれば、アップグレードに失敗した要求と見なして `MissingUpgrade` を返す。
前段が `Upgrade` を取り除いてしまった設定の誤りに、気づけるようにするためである。
`Transfer-Encoding` があるか、`Content-Length` が `0` 以外なら、本文を持つ要求として `Body` で断る。
101 のあとに続くバイト列はフレームとして読むので、前段が本文と見なすものを、リレーがフレームと見なさないようにするためである。
`Sec-WebSocket-Key` は、使わない末尾の 4 ビットが 0 でない base64 も通す。
文字をでたらめに書いて鍵を作る実装があるためである。

### 前段が付けるヘッダー

値は前後の空白を除いた生のバイト列で返す。
信用してよいかどうかは、呼び出し側が決める。

同じ名前のヘッダーが複数あるときの扱いは、`header`（最初の 1 つ）、`unique_header`（無い、1 つ、重複を区別する）、`header_values`（すべて）から選ぶ。

接続元のアドレスを決めるときは、次のとおりにする。

- `X-Forwarded-For` には `last_x_forwarded_for` を使う。
  最後の行の、いちばん右の値が、直前の前段の付けたものである。
  既にある行の右に足す前段も、新しい行を加える前段も、これで読める。
  それより左と上の値は、送り主が自由に書ける。
- それ以外のヘッダー（`CF-Connecting-IP`、`X-Real-IP` など）には `unique_header` を使う。
  値を 1 つだけ持つはずのものが重なっているときは、どれが前段の付けたものかを区別できない。
- 信用する前段から来て、値が 1 つに決まらない要求は断る。
  `Missing`、`Duplicate`、アドレスとして読めない値の、どれも同じ扱いにする。
  前段のアドレスを代わりに使うと、わざと重複させた送り主が、ほかの全員と同じ枠に入って上限を使い切るか、上限を抜けるかのどちらかになる。

新しい前段が別の名前のヘッダーを使うときも、`unique_header` に名前を渡せば読める。

## フレームの検査

| エラー | RFC 6455 の節 | close の符号 |
| ------ | ------------- | ------------ |
| `UnmaskedFrame`、`MaskedFrame` | 5.1 | 1002 |
| `ReservedBits`、`UnknownOpcode` | 5.2 | 1002 |
| `NonMinimalLength`、`LengthOverflow` | 5.2 | 1002 |
| `UnexpectedContinuation`、`ExpectedContinuation` | 5.4 | 1002 |
| `FragmentedControl`、`ControlTooLong` | 5.5 | 1002 |
| `ClosePayloadLength`、`CloseCode` | 5.5.1、7.4 | 1002 |
| `InvalidUtf8` | 5.6、8.1 | 1007 |
| `MessageTooLarge` | 7.4.1、10.4 | 1009 |

検査は、バイトが届く順にする。
区切り方によって、見つかる誤りが変わらないようにするためである。
大きさの上限は、長さを読んだ時点で、マスクの鍵を待たずに確認する。
分割されたメッセージは合計で数え、制御フレームは数えない。
UTF-8 は、メッセージが完成した時点で検査する。
文字の途中で分割されていてもよい。
close の符号は、1000 から 1003、1007 から 1014、3000 から 4999 を通す。

`accept_rsv1` を真にすると、RSV1 の立ったメッセージを `Message::Compressed` として、展開せずに渡す。
RSV1 が許されるのはメッセージの最初のフレームだけで、続きのフレームと制御フレームでは `ReservedBits` になる（RFC 7692 の 6）。

## permessage-deflate の入れ方の見通し

圧縮そのものは、まだ実装していない。
圧縮と展開の状態は、`Decoder` には持たせず、ワーカーに 1 組だけ置く。

### 交渉

1. `Request::deflate_offers` を希望の順に見て、応じられる最初のものを選ぶ。
2. `Upgrade::write_response` に `Sec-WebSocket-Extensions` を渡して答える。
   値は `permessage-deflate; server_no_context_takeover; client_no_context_takeover` を基本にする。
   この 2 つの引数は、申し出に無くてもサーバーから付けてよい。
3. 申し出に `server_max_window_bits` があれば、応じる以上は、その値以下を答えに含める。
   `client_max_window_bits` は、申し出にあるときだけ答えに含めてよい。

`*_no_context_takeover` は、メッセージごとに辞書を捨てる決まりである。
圧縮の状態を接続の間で使い回せるので、接続 1 本あたりのメモリは増えない。
辞書を持ち越す設定にすると、接続ごとに、展開で 32 KiB あまり、圧縮で 256 KiB ほど（zlib の既定）が要る。

### 受信

1. 応じた接続だけ、`accept_rsv1` を真にする。
2. `Message::Compressed` の `data` に `00 00 ff ff` を足して、展開する。
3. 展開した後の大きさにも上限を持つ。
   `max_message_bytes` は圧縮されたままの大きさしか見ないので、展開しながら数え、超えた時点で 1009 を返して閉じる。
4. `text` が真なら、展開した後に UTF-8 を検査する。
   正しくなければ 1007 を返して閉じる。

### 送信

配信するメッセージは `["EVENT","購読の ID",イベント]` で、購読の ID だけが接続ごとに違う。
DEFLATE はブロックをつないだ形式なので、違うところと同じところを別のブロックにでき、イベントの圧縮は 1 回で済む。

1. `イベント]` を空の辞書で 1 回だけ圧縮し、`Z_SYNC_FLUSH` で終える。
   結果はバイトの境目で終わり、末尾が `00 00 ff ff` になるので、この 4 バイトを取り除く。
2. 接続ごとに、`["EVENT","購読の ID",` を無圧縮のブロックにする。
   `00`、長さ（2 バイト、リトルエンディアン）、その補数（2 バイト）、本文の順に書く。
   増えるのは 5 バイトだけである。
3. RSV1 を立てたヘッダー（`FrameHeader::encode`）、2、1 の順に、まとめて書き込む。

1 の中の後方参照は距離で書かれていて、1 の外を指さないので、前に何を付けても正しく展開できる。
この形は、zlib で展開して元に戻ることを確認してある。
ただし、相手の `server_max_window_bits` より遠い距離を使ってはいけない。
小さいウィンドウを求めた接続には圧縮せずに送れば、圧縮の結果は 1 種類で済む。
圧縮しないメッセージ（RSV1 が 0）は、交渉した後でもいつでも送れる。
`OK` や `EOSE` のような短いものは圧縮しない。

## テストと計測

| 場所 | 内容 |
| ---- | ---- |
| `src/` の中の `tests` | ヘッダーの符号化、マスク、応答の検査、拡張の書式 |
| `tests/frames.rs` | RFC 6455 の 5.7 の例、境界の長さ、すべてのエラーの経路、メモリの増え方と解放、完成しないメッセージの番号 |
| `tests/requests.rs` | アップグレードの条件、`Host` と本文の検査、ヘッダーの引き方、上限、改行の扱い |
| `tests/properties.rs` | 任意の分割と区切りでの往復、小さい上限、でたらめなバイト列、壊したフレーム（proptest） |
| `tests/interop.rs` | tungstenite との相互運用。メモリの中のパイプでつなぎ、ソケットは使わない |
| `tests/usage.rs` | この文書の例。読み取り用のバッファの使い回し、本文の共有、要求への答え方、時間切れの判定 |
| `benches/frames.rs` | 復号、マスク、ヘッダーの符号化、ハンドシェイクの速さ（criterion） |

復号の計測は、毎回、元のバイト列を写してから測る。
`decode` がバッファをその場で書き換えるためで、写す時間は計測に含めない。
計測の結果は `docs/benchmarks.md` にある。

## unsafe の前提

`unsafe` は使っていない。
`src/lib.rs` の `#![forbid(unsafe_code)]` で禁止している。
