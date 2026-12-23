# sabotenic-ws

WebSocket（RFC 6455）のエンコードとデコード。
入出力もランタイムも時計も持たない。
受信バイト列を渡すとメッセージを取り出せ、送信メッセージを渡すとバイト列を生成するだけのクレートである。
リレー全体の設計は `docs/architecture.md` にある。

## 流れ

1. `parse_request` で HTTP リクエストヘッダーを読む。
2. `Request::upgrade` で WebSocket アップグレード要求かどうかを判定する。
   アップグレードなら `Upgrade::write_response` で応答し、通常の HTTP リクエストなら `write_response` で応答する。
3. 接続ごとに `Decoder` を 1 つ作り、受信バイト列を `Decoder::decode` に渡して `Message` を受け取る。
4. `encode_text` などで送信フレームを生成する。
   同一本文を多数の接続へ送るときは `encode_header` でヘッダーのみを生成する。

## 公開 API

### HTTP リクエスト

| 名前 | 内容 |
| ---- | ---- |
| `parse_request(buf: &[u8], max_head_bytes: usize) -> Result<Option<Request<'_>>, RequestError>` | リクエストヘッダーを読む。不足していれば `None` |
| `DEFAULT_MAX_HEAD_BYTES`、`MAX_HEADERS` | ヘッダーサイズの既定上限（8 KiB）とヘッダー数の上限（64） |
| `Request::head_len()` | ヘッダー長（空行まで）。`buf` のこの位置以降はボディまたはフレーム |
| `Request::method()`、`target()`、`path()`、`query()`、`minor_version()` | リクエスト行の内容 |
| `Request::header(name)` | 名前が一致する最初の値 |
| `Request::unique_header(name) -> SingleHeader<'_>` | 「無し」（`Missing`）、「1 つ」（`One(値)`）、「重複」（`Duplicate`）を区別して返す |
| `Request::header_values(name)` | 名前が一致する値を到着順にすべて返す |
| `Request::headers()` | 全ヘッダーを到着順に返す |
| `Request::host()`、`origin()`、`user_agent()` | `header` と同じ検索方法 |
| `Request::x_real_ip()`、`cf_connecting_ip()` | `unique_header` と同じ検索方法 |
| `Request::last_x_forwarded_for() -> SingleHeader<'_>` | `X-Forwarded-For` の最後の行のいちばん右の値。`Duplicate` は返さない |
| `Request::accept()`、`x_forwarded_for()`、`forwarded()` | `header_values` と同じ検索方法 |
| `Request::accepts(media_type)` | `Accept` にそのメディアタイプが含まれるか。NIP-11 では `application/nostr+json` を渡す |
| `Request::has_media_type(media_type)` | `Content-Type` が 1 つだけあり、そのメディアタイプを示しているか。パラメーター（`;` 以降）は見ない |
| `Request::body_length() -> Result<u64, BodyLengthError>` | `Content-Length` の値。ボディを読む前に呼び、上限と比較する |
| `Request::expects_continue()` | HTTP/1.1 以降で `Expect: 100-continue` が付いているか |
| `Request::subprotocols()` | `Sec-WebSocket-Protocol` の提案を希望順に返す |
| `Request::deflate_offers()` | permessage-deflate の提案（`deflate::DeflateOffer`）を希望順に返す |
| `Request::upgrade() -> Result<Option<Upgrade>, UpgradeError>` | アップグレード判定 |
| `RequestError`、`UpgradeError` の `status()` と `headers()` | 拒否時のステータスコードとヘッダー。`write_response` にそのまま渡せる |
| `BodyLengthError::status()` | 拒否時のステータスコード。`Content-Length` が無ければ 411、不正か重複なら 400、`Transfer-Encoding` があれば 501 |
| `accept_key(key: &[u8]) -> [u8; 28]` | `Sec-WebSocket-Accept` の計算 |

### HTTP レスポンス

| 名前 | 内容 |
| ---- | ---- |
| `Upgrade::write_response(&self, out: &mut Vec<u8>, headers: &[(&str, &str)]) -> Result<(), ResponseError>` | `101 Switching Protocols` を書き足す |
| `write_response(out, status: u16, headers, body: &[u8]) -> Result<(), ResponseError>` | レスポンスを書き足す。`Content-Length` は自動付与される |
| `write_response_head(out, status, headers, body_len: usize) -> Result<(), ResponseError>` | ヘッダー部だけを書き足す。HEAD 応答やボディを別送信するときに使う |

エラー時は `out` を変更しない。
ヘッダー名は token、値は改行を含む制御文字を含まないものに限る。
`Content-Length` と `Transfer-Encoding` は渡せない。
`Upgrade::write_response` には `Upgrade`、`Connection`、`Sec-WebSocket-Accept` も渡せない。
ステータスコードは 200 から 599 で、204 と 304 にはボディを付けられない。

### フレームのデコード

| 名前 | 内容 |
| ---- | ---- |
| `DecoderConfig { role, max_message_bytes, accept_rsv1 }` | 既定はサーバー側、128 KiB、RSV1 は非許可 |
| `Decoder::new(config)` | 接続開始時の状態を生成する。メモリ確保はしない |
| `Decoder::decode(&mut self, input: &mut &mut [u8]) -> Result<Option<Message<'_>>, ProtocolError>` | `input` の先頭からメッセージを 1 つ取り出し、読んだ分だけ `input` を進める |
| `Decoder::is_idle()` | フレーム途中でもメッセージ途中でもないか |
| `Decoder::unfinished_message() -> Option<u32>` | 未完成メッセージの番号。無ければ `None`。タイムアウト判定に使う |
| `Decoder::heap_bytes()` | 組み立て用に確保しているヒープサイズ |
| `Message` | `Text(&str)`、`Binary`、`Compressed { text, data }`、`Ping`、`Pong`、`Close(Option<Close>)` |
| `Close { code, reason }`、`CloseCode` | close フレームの本文。`CloseCode` はフレームに記述可能な値のみを保持する |
| `ProtocolError::close_code()` | 相手に返すクローズコード |

`decode` は `None` が返るまで同じ `input` で繰り返し呼ぶ。
`None` が返ったときは `input` を読み切っているため、バッファを即座に再利用してよい。
`None` まで呼ばないと、渡し終えたメッセージ領域が残ったままになる。
`input` の中身はマスク解除のためその場で書き換える。
入力の分割境界は自由で、1 バイトずつ渡してもまとめて渡しても結果は同じになる。

close を受け取った後は受信バイト列を破棄して `None` を返す。
エラーを返した後は何を渡しても同じエラーを返す。
エラーまたは close の後はその接続の `Decoder` を破棄する。
再利用の余地は無く、close の送信完了待ち中も保持し続けるとメモリが解放されないためである。

### フレームのエンコード

| 名前 | 内容 |
| ---- | ---- |
| `encode_header(opcode, payload_len, fin) -> HeaderBytes` | ヘッダーだけを生成する。最大 10 バイトで `&[u8]` として扱える |
| `encode_text(out, &str)`、`encode_binary(out, &[u8])` | 1 フレームのメッセージを書き足す |
| `encode_ping(out, &[u8])`、`encode_pong(out, &[u8])` | 125 バイトを超えたら `ControlTooLong` を返し何も書かない |
| `encode_close(out, Option<(CloseCode, &str)>)` | 理由が 123 バイトを超えたら文字境界で切り捨てる |
| `FrameHeader { opcode, fin, rsv1, mask }` の `encode(payload_len)` と `write_frame(out, payload)` | 分割、RSV1、マスクを指定する。制御フレームの長さと FIN は検査しない |
| `client::encode_text` など | クライアントとして送信する関数。末尾の引数にマスク鍵を渡す |
| `apply_mask(data, key)` | マスクを適用する。再適用で元に戻る |

マスク鍵は呼び出し側が渡す。
RFC 6455 の 5.3 は、鍵をフレームごとに予測不能な値にするよう求めている。

配信ではイベントの JSON を 1 つだけ保持し、購読ごとに前後だけを変えて送信する。

```rust
let before = format!(r#"["EVENT","{subscription}","#);
let len = before.len() + event.len() + 1;
let header = encode_header(OpCode::Text, len, true);
let parts: [&[u8]; 4] = [&header, before.as_bytes(), event, b"]"];
```

`parts` を `writev` などでまとめて書き込む。

## tokio で 1 本の接続を扱う例

読み取り用バッファはワーカーに 1 つだけ置き、全接続で使い回す。
バッファを借りている間は `await` しない。
`Request` は約 2 KiB あるため `await` をまたいで保持しない。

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

`encode_pong` の結果を無視しているのは、受信した ping のペイロードが必ず 125 バイト以下で失敗しないためである。
この例にはタイムアウト、書き込み停滞、接続数制限は含まれていない。
それらはリレー本体側で追加する。

### リクエストへの応答方法

`on_head` は次のように書く。
同じコードを `tests/usage.rs` に置いて動作を確認している。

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

- **接続元**：直接の接続元が信頼できるリバースプロキシの場合のみ `client_address` を呼ぶ。
  `None` が返ったら 400 で拒否する。
  信頼できるリバースプロキシからの要求で値が 1 つに決まらないものを、リバースプロキシの IP アドレスでカウントしてはならない（「リバースプロキシが付与するヘッダー」）。
- **パス**：接続を受け付けるのは `/` のみとし、ほかは 404 で拒否する（NIP-01）。
  `path` は `?` より前だけを返すため、`?` 以降は判定に含まれない。
  `http://` などで始まる形式のリクエストでも、ホスト部を除いたパスを返す。
- **NIP-11**：CORS の 3 つのヘッダーを付与する（NIP-11 の MUST）。
  `Access-Control-Allow-Headers` と `Access-Control-Allow-Methods` は、ブラウザーが本リクエストの前に送る `OPTIONS` 応答で読まれる。
  そのため `OPTIONS` にも同じヘッダーで応答する。

### 接続の閉じ方

- アップグレード以外のリクエストに応答したら必ず接続を閉じる。
  このクレートはリクエストボディを読まない。
  ボディを受け取る場合は、`body_length` が返した長さだけを呼び出し側で読む。
  `body_length` は、境界の解釈がリバースプロキシと食い違う余地を残さないよう、`Transfer-Encoding` のあるリクエストと、`Content-Length` が複数あるリクエストをエラーにする。
  閉じずに続きを読むとボディを次のリクエストとして解釈してしまい、リバースプロキシとリレーでリクエスト境界が食い違う。
  `RequestError` と `UpgradeError` の `headers()` は `Connection: close` を含む。
  自前で組み立てるレスポンスにも付与する。
- close を返したらサーバー側から先に接続を切る（RFC 6455 の 7.1.1）。
  クライアントによってはサーバー側の切断を待つ実装がある。

### タイムアウト

時計を持たないため、時間計測は呼び出し側で行う。
次の 3 つに上限を設ける。

- **リクエストヘッダー**：接続してから `parse_request` が `None` 以外を返すまで。
- **無通信時間**：ping を送信し、一定時間 1 バイトも届かなければ閉じる。
- **メッセージ未完成時間**：上記 2 つでは次の攻撃的接続を切れない。
  FIN 無しのフレームで上限近くまでバッファさせ、その後は空の継続フレームや pong だけを送り続ける接続である。
  バイト自体は届き続けるため無通信タイムアウトに掛からない。

3 つ目は `unfinished_message` で判定する。
返却される番号はメッセージが完成するたびに変化する。
途中に挟まった ping や pong、空の継続フレームでは変わらない。
一定間隔（ping 送信間隔など）ごとに次の判定を行い、真なら閉じる。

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

連続して 2 回同じ番号が見えたら、少なくとも 1 間隔のあいだ同じメッセージが完成していない。
切断までの時間は間隔の 1 倍から 2 倍になる。
間隔は、低速な回線のクライアントでも `max_message_bytes` サイズのメッセージを送り切れる長さに設定する。
`is_idle` だけでは、同じメッセージが停滞しているのか、確認のたびに別メッセージの途中なのかを区別できない。
クローズコードは 1008（`CloseCode::POLICY_VIOLATION`）を使う。
close またはエラーの後は番号が変わらないため、`Decoder` を保持していても閉じ終わらない接続を同じ判定で検出できる。

## メモリの持ち方

読み取り用バッファは `Decoder` に持たせず、呼び出し側で 1 つだけ保持する。

- 1 回の読み取りに全体が収まったメッセージは、読み取り用バッファ内でマスク解除し、そのまま借用して返す。
  メモリ確保もコピーも行わない。
- 読み取り境界をまたいだメッセージだけを `Decoder` 内に蓄える。
  バッファは受信量に応じて倍増させる。
  これから届きうる量を超えて確保することはない。
- メッセージを渡し終えたら、次の `decode` 呼び出しでバッファを解放する。
- エラーを返すときはその場ですべて解放する。
  close を返すときは組み立て途中のメッセージをその場で解放し、close ペイロード（最大 125 バイト）だけを残す。

接続 1 本あたりの見積もりは次のとおり。

| 状態 | `Decoder` 本体 | ヒープ |
| ---- | -------------- | ------ |
| 未受信 | 104 バイト以下 | 0 |
| ヘッダーだけ受信 | 同じ | 0（ヘッダーに記載された長さでは確保しない） |
| メッセージ受信中 | 同じ | 受信量の 2 倍か 4 KiB の大きいほうまで。ただし残りの長さと上限を超えない |
| 分割メッセージ受信中 | 同じ | 上と同じ。合計長が不明なため `max_message_bytes` が上限 |

分割メッセージの間に挟まった制御フレームが読み取り境界をまたぐと、さらに最大 125 バイトを消費する。
バッファ拡張時は古い領域と新しい領域が一時的に両方存在する。

`Decoder` 内の `message_then_control` は、前半（`message_len` まで）が組み立て中のメッセージ、後半が読み取り境界をまたいだ制御フレームである。
1 つのバッファを共用するため、制御フレーム用の固定領域を接続ごとに持たずに済む。

`delivered_text` は、`Decoder` 内に蓄えた text を渡している間だけ使う。
UTF-8 検証済みのデータを `String` として保持することで、検証は 1 回で済み、エラー時に即座に解放できる。

## リクエストの検証

ヘッダーが上限を超えると判明した時点で、続きを待たずにエラーにする。
上限チェックは解析の前に行うため、上限より先のバイトは読まない。
不足している場合は続きを連結して先頭から渡し直す。

HTTP/1.1 リクエストに `Host` が無いか、バージョンによらず 2 つ以上あれば、アップグレードでなくても拒否する（RFC 9112 の 3.2）。
`Host` の値自体は検査しない。
HTTP/1.0 リクエストには `Host` が無くてもよい。

改行は CRLF のほかに LF 単体も許容し、リクエスト前の空行は読み飛ばす（RFC 9112 の 2.2 が許容）。
単独の CR と、空白で始めて前の行に続けるヘッダー（obs-fold）は拒否する。
寛容に読んでもリクエスト境界が食い違わないのは、ボディを持つアップグレードを拒否し、ほかのリクエストには応答後に接続を閉じるためである。

| エラー | ステータスコード |
| ------ | ---------------- |
| `RequestError::HeadTooLarge`、`TooManyHeaders` | 431 |
| `RequestError::UnsupportedVersion` | 505 |
| `RequestError::Malformed`、`Host` | 400 |
| `UpgradeError::Method` | 405（`Allow: GET`） |
| `UpgradeError::Version`、`MissingUpgrade` | 426（`Sec-WebSocket-Version: 13`、`Upgrade: websocket`） |
| `UpgradeError::HttpVersion`、`MissingConnection`、`Body`、`Key`、`Extensions` | 400 |

アップグレード条件は RFC 6455 の 4.2.1 に従う。
`Upgrade: websocket` が無くても `Sec-WebSocket-Key` があれば、アップグレードに失敗したリクエストとみなして `MissingUpgrade` を返す。
リバースプロキシが `Upgrade` を除去してしまった設定エラーに気づけるようにするためである。
`Transfer-Encoding` があるか `Content-Length` が `0` 以外なら、ボディを持つリクエストとして `Body` で拒否する。
101 応答の後に続くバイト列はフレームとして読むため、リバースプロキシがボディと解釈するものをリレーがフレームと誤認しないようにするためである。
`Sec-WebSocket-Key` は、未使用の末尾 4 ビットが 0 でない base64 も許容する。
ランダム文字列から鍵を生成する実装が存在するためである。

### リバースプロキシが付与するヘッダー

値は前後の空白を除いた生バイト列で返す。
信用してよいかどうかは呼び出し側が判断する。

同一名ヘッダーが複数ある場合の扱いは、`header`（最初の 1 つ）、`unique_header`（無し・1 つ・重複を区別）、`header_values`（すべて）から選択する。

接続元の IP アドレスを決めるときは次のとおりにする。

- `X-Forwarded-For` には `last_x_forwarded_for` を使う。
  最後の行のいちばん右の値が直前のリバースプロキシが付与した値である。
  既存行の右に追記するリバースプロキシも、新しい行を追加するリバースプロキシも、これで正しく読める。
  それより左や上の値は送信元が自由に詐称できる。
- それ以外のヘッダー（`CF-Connecting-IP`、`X-Real-IP` など）には `unique_header` を使う。
  値を 1 つだけ持つはずのヘッダーが重複している場合、どれがリバースプロキシの付与した値か判別できない。
- 信頼できるリバースプロキシから到着し、値が 1 つに定まらないリクエストは拒否する。
  `Missing`、`Duplicate`、IP アドレスとして解釈不能な値はいずれも同じ扱いにする。
  代わりにリバースプロキシのアドレスを使うと、意図的に重複させた送信元がほかの全員と同じ制限枠に入って上限を使い切るか、上限をバイパスするかのどちらかになる。

別の名前のヘッダーを使うリバースプロキシであっても、`unique_header` に名前を渡せば対応できる。

## フレームの検証

| エラー | RFC 6455 の節 | クローズコード |
| ------ | ------------- | -------------- |
| `UnmaskedFrame`、`MaskedFrame` | 5.1 | 1002 |
| `ReservedBits`、`UnknownOpcode` | 5.2 | 1002 |
| `NonMinimalLength`、`LengthOverflow` | 5.2 | 1002 |
| `UnexpectedContinuation`、`ExpectedContinuation` | 5.4 | 1002 |
| `FragmentedControl`、`ControlTooLong` | 5.5 | 1002 |
| `ClosePayloadLength`、`CloseCode` | 5.5.1、7.4 | 1002 |
| `InvalidUtf8` | 5.6、8.1 | 1007 |
| `MessageTooLarge` | 7.4.1、10.4 | 1009 |

検証はバイト到着順に行う。
分割境界によって検出されるエラーが変わらないようにするためである。
サイズ上限は長さフィールドを読み取った時点で、マスク鍵を待たずに確認する。
分割されたメッセージは合計サイズでカウントし、制御フレームは数えない。
UTF-8 はメッセージが完成した時点で検証する。
文字の途中で分割されていてもよい。
クローズコードは 1000 から 1003、1007 から 1014、3000 から 4999 を許容する。

`accept_rsv1` を真にすると、RSV1 が立ったメッセージを `Message::Compressed` として展開せずに渡す。
RSV1 が許可されるのはメッセージの先頭フレームだけであり、継続フレームと制御フレームでは `ReservedBits` になる（RFC 7692 の 6）。

## permessage-deflate の実装方針

圧縮自体は未実装である。
圧縮と展開の状態は `Decoder` に持たせず、ワーカーに 1 組だけ配置する。

### ネゴシエーション

1. `Request::deflate_offers` を希望順に走査し、対応可能な最初の提案を選択する。
2. `Upgrade::write_response` に `Sec-WebSocket-Extensions` を渡して応答する。
   値は `permessage-deflate; server_no_context_takeover; client_no_context_takeover` を基本とする。
   この 2 つのパラメーターは提案に含まれていなくてもサーバーから付与してよい。
3. 提案に `server_max_window_bits` が含まれていれば、応答にもその値以下を含める。
   `client_max_window_bits` は提案に含まれているときだけ応答に含めてよい。

`*_no_context_takeover` はメッセージごとに辞書を破棄する仕様である。
圧縮状態を接続間で使い回せるため、接続 1 本あたりのメモリは増加しない。
辞書を持ち越す設定にすると、接続ごとに展開で 32 KiB あまり、圧縮で約 256 KiB（zlib の既定値）が必要になる。

### 受信

1. 圧縮を有効にした接続のみ `accept_rsv1` を真にする。
2. `Message::Compressed` の `data` に `00 00 ff ff` を足して展開する。
3. 展開後のサイズにも上限を設ける。
   `max_message_bytes` は圧縮状態のサイズしか見ないため、展開しながらカウントし、超過した時点で 1009 を返して閉じる。
4. `text` が真なら、展開後に UTF-8 を検証する。
   不正であれば 1007 を返して閉じる。

### 送信

配信メッセージは `["EVENT","購読 ID",イベント]` であり、購読 ID だけが接続ごとに異なる。
DEFLATE はブロック連結形式のため、異なる部分と共通部分を別ブロックに分けられ、イベント本体の圧縮は 1 回で済む。

1. `イベント]` を空の辞書で 1 回だけ圧縮し、`Z_SYNC_FLUSH` で終える。
   結果はバイト境界で終わり末尾が `00 00 ff ff` になるため、この 4 バイトを取り除く。
2. 接続ごとに `["EVENT","購読 ID",` を無圧縮ブロックにする。
   `00`、長さ（2 バイト、リトルエンディアン）、その補数（2 バイト）、本文の順に書き出す。
   オーバーヘッドは 5 バイトだけである。
3. RSV1 を立てたヘッダー（`FrameHeader::encode`）、2、1 の順にまとめて書き込む。

1 の中の後方参照は相対距離で記録されており 1 の外を指さないため、直前に何を付けても正しく展開できる。
この形式は zlib で展開して元に戻ることを確認済みである。
ただし、相手の `server_max_window_bits` より遠い距離を使用してはならない。
小さいウィンドウを要求した接続には無圧縮で送信すれば、圧縮結果は 1 種類で済む。
非圧縮メッセージ（RSV1 が 0）はネゴシエーション後もいつでも送れる。
`OK` や `EOSE` のような短いメッセージは圧縮しない。

## テストとベンチマーク

| 場所 | 内容 |
| ---- | ---- |
| `src/` 内の `tests` | ヘッダーのエンコード、マスク、レスポンス検証、拡張書式 |
| `tests/frames.rs` | RFC 6455 の 5.7 の例、境界長、全エラー経路、メモリ増加と解放、未完成メッセージ番号 |
| `tests/requests.rs` | アップグレード条件、`Host` とボディの検査、ヘッダー検索、上限、改行処理 |
| `tests/properties.rs` | 任意の分割と境界での往復、小さい上限、ランダムバイト列、破損フレーム（proptest） |
| `tests/interop.rs` | tungstenite との相互運用。メモリ内パイプで接続しソケットは不使用 |
| `tests/usage.rs` | 本文書の例。読み取り用バッファの再利用、本文共有、リクエスト応答、タイムアウト判定 |
| `benches/frames.rs` | デコード、マスク、ヘッダーのエンコード、ハンドシェイク性能（criterion） |

デコードのベンチマークは毎回元のバイト列をコピーしてから計測する。
`decode` がバッファをその場で書き換えるためであり、コピー時間は計測に含めない。
ベンチマーク結果は `docs/benchmarks.md` にある。

## unsafe の前提

`unsafe` は使っていない。
`src/lib.rs` の `#![forbid(unsafe_code)]` で禁止している。
