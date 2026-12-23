# 開発用ツールの使い方

`tools/` の Python ツールは、リレー本体の受け入れテストとベンチマークに使う。
リレー本体のビルドと実行には不要である。
コマンドはいずれもプロジェクトルートで実行する。

```sh
uv sync
uv run pytest
uv run ruff check tools
uv run ruff format --check tools
```

`uv run pytest` は、ツール自身のテストと、参照実装リレーを対象にした適合性テストを実行する。

| 場所                 | 中身                                                    |
| -------------------- | ------------------------------------------------------- |
| `tools/nostr/`       | 共通部品（シリアライズ、署名、クライアント、NIP ごとの機能） |
| `tools/refrelay/`    | 参照実装リレー                                          |
| `tools/conformance/` | 適合性テスト                                            |
| `tools/loadgen/`     | 負荷生成ツール                                          |
| `tools/soak/`        | 混合負荷と強制終了の試験                                |
| `tools/fuzz/`        | 不正な入力の試験                                        |
| `tools/tests/`       | ツール自身のテスト                                      |

`tools/` の Python にはコメントと docstring を書かない。
`tools/tests/test_no_comments.py` がこれを検証する。
説明は名前、型注釈、テスト名で表現し、不足分はこの文書に書く。

`tools/tests/test_docs.py` は、文書どうしの参照と、文書に書いた設定項目を検証する。

- ファイル名（省略すると同じ文書）と、かぎ括弧で囲んだ節名で参照している節が存在する。節名は一部だけでもよい。
- 設定の節と項目名をつないだ表記（`limits.allowed_kinds` など）の項目が、`config/relay.example.toml` に存在する。廃止した項目を説明するときは、テストの `REMOVED_KEYS` に加える。
- 項目名の直後に書いた既定値が、`config/relay.example.toml` の値と一致する。

`HANDOFF.md` は対象に含めない。作業の途中の記録であり、節名が変わるたびに書き換える文書ではないためである。
設定サンプルとコードの既定値の照合と、NIP の表の照合は、`sabotenic-relay` の `config` のテストが行う。

## 共通部品

署名と検証（`schnorr.py`）には、libsecp256k1 のバインディングである `btclib-libsecp256k1` を使う。

イベント（`event.py`）は JSON をそのまま読み書きできる `dict` で扱う。
シリアライズでエスケープするのは NIP-01 が挙げる 7 文字だけで、ほかの制御文字はそのまま入れる。
`serialize` と `compute_id` に `escape_other_controls=True` を渡すと、残りの制御文字（U+0000 から U+001F）を `\u00xx` と書く形式になる。
`sign_with_id` は指定された ID に署名するため、別の形式で計算した ID を持つイベントを作成できる。
`sign_fields_unchecked` は中身を検証しないため、意図的に壊したイベントも作成できる。
`verify_signature_over_id` は `id` への署名だけを検証し、`id` が内容と一致するかは確認しない。
`Key.from_label` は文字列のハッシュから、何度でも同じになるテスト用の鍵を生成する。

クライアント（`client.py` の `RelayClient`）は、応答を待っているときにだけ受信する。
待機中のものと異なるメッセージは保持しておき、後の呼び出しで返す。
1 つの接続を複数のタスクから同時に使用しない。
環境変数のプロキシは使用しない。
`RelayClient.open` の `headers` には、アップグレードのリクエストに追加するヘッダーを渡す。
`RelayClient.open` と `open_websocket` に `unix_socket` を渡すと、Unix ドメインソケットへ接続する。

`nip11.py` の `http_get` は、4xx と 5xx も例外にせず応答として返す。
NIP-11 のリクエストには、ブラウザーと同様に `Origin` ヘッダーを付与する。
`net.py` の `is_loopback_url` は名前解決をせず、URL 文字列だけで判定する。
`normalize_relay_url` は、スキームとホスト名の大文字小文字、省略されたポート番号、末尾の `/` の違いを取り除く。`ws` と `wss` 以外の URL には `None` を返す。

### NIP ごとの機能

リレー本体の Rust コードを参照せず、NIP の本文だけから実装している。
両者の結果が一致しなければ、どちらかが仕様を読み違えている。
どれも依存関係を追加しない。

| ファイル        | 対象   | 内容                                                                              |
| --------------- | ------ | --------------------------------------------------------------------------------- |
| `nip29.py`      | NIP-29 | グループ宛てのイベント（`h` タグ付き）の作成と、状態イベントのメンバーの読み取り |
| `nip42.py`      | NIP-42 | kind 22242 の作成と検証、理由文の `auth-required:` と `restricted:` の判別         |
| `nip43.py`      | NIP-43 | 参加と離脱の申請の作成、リレーの公開鍵（`self`）との照合、メンバー一覧とロールの読み取り |
| `hll.py`        | NIP-45 | `hll` の復元、結合、推定。フィルターからの `offset` の計算と、公開鍵からのレジスターの計算 |
| `nip59.py`      | NIP-59 | gift wrap（kind 1059）の外側のイベントの作成。`content` は暗号文ではなく固定の文字列 |
| `nip62.py`      | NIP-62 | kind 62 の作成と、`relay` タグが対象リレーを指すかの判定                          |
| `negentropy.py` | NIP-77 | Negentropy プロトコル v1 のメッセージの読み書きと、クライアント側とサーバー側の処理 |
| `nip77.py`      | NIP-77 | `RelayClient` を使った同期の実行（`synchronize`）                                 |
| `nip86.py`      | NIP-86 | 管理 API の呼び出し（`call`）                                                     |
| `nip98.py`      | NIP-98 | `Authorization` ヘッダーの作成と検証                                              |

認証（`RelayClient`）：

- リレーから届いた `AUTH` は `recv` の結果に含めず、最後の challenge を `challenge` に保持する。
- `wait_for_challenge` は challenge が届くまで待つ。`authenticate` は challenge への署名と送信を行い、`OK` を返す。
- `send_auth` は、渡されたイベントをそのまま `AUTH` で送る。不正なイベントを送るときに使う。

同期（`RelayClient` と `nip77.py`）：

- `neg_open` と `neg_msg` は、リレーの `NEG-MSG` をバイト列で返す。`NEG-ERR` は例外 `SyncRefused` になり、4 番目以降の要素は `raw` に残る。
- `synchronize` は、手元のイベント（`item_of` で変換する）とリレーのイベントの差分を求める。
  `have` は手元だけにある ID、`need` はリレーだけにある ID である。イベントは転送しない。
- `negentropy.py` は読みやすさを優先している。フィンガープリントは毎回すべての ID から計算するため、大きな集合には向かない。
- 範囲は 16 個に分割する。32 件以下の範囲はフィンガープリントにせず ID の一覧を送る。どちらも仕様が実装に任せている値である。
- `frame_size_limit` は 16 進数にする前のバイト数である。下限は 141 で、境界の長さが最大でも、1 往復ごとに必ず処理が進む大きさである。
- 最短でない `Varint`、昇順でない境界、無限大の境界より後の範囲は、不正なメッセージとして拒否する。

仕様の本文から決まらない点と、本文の例の誤りは次のとおり。

- `offset` の計算（NIP-45）の「position 32」は、0 から数えた 32 番目とみなす。
- 管理 API（NIP-86）の `u` タグは、本文が「リレーの URL」とするため `ws://` または `wss://` の URL にする。
  NIP-98 の本文は、リクエストの URL と完全に一致することを求めている。`http://` の URL で署名する場合は、`call` の `signed_url` に渡す。
- NIP-98 の例のイベントは、`id` が内容から計算した値と一致しない。`sig` は `id` に対しては正しい。
  例は、ヘッダーを読めることの確認だけに使う。検証は通らない。
- NIP-45 の 2 番目の `hll` の例は、アルゴリズムから得られる最大値（185）を超えるレジスター（239）を含み、推定値も `count` と合わない。テストには最初の例だけを使う。

## 参照実装リレー

```sh
uv run python -m tools.refrelay --port 0
```

127.0.0.1 で待ち受け、ポート番号を標準出力に 1 行で出力する。
`--port 0`（既定）は空きポートを選択する。
停止するまで動作し、データはメモリ内だけに保持する。
ログは標準エラーに出力する。
公開用途には使わない。

対応するのは NIP-01、09、11、40、42、45、62、70、77（70 は、保護されたイベントと、それを埋め込んだリポストの拒否のみ）。
性能は考慮していないため、ベンチマークの基準には使わない。

| オプション                   | 意味                                                                                   |
| ---------------------------- | -------------------------------------------------------------------------------------- |
| `--auth-required`            | すべての要求と投稿に認証を求める。NIP-11 の `auth_required` を true にする             |
| `--auth-read-kinds <kind>`   | 指定した kind（カンマ区切り）を、認証済みの作者か、`p` タグの宛先だけに返す             |
| `--auth-write-kinds <kind>`  | 指定した kind の投稿に認証を求める                                                     |
| `--allow-pubkey <公開鍵>`    | 上の 3 つで、認証済みの鍵のうち許可するもの（複数指定可）。ほかの鍵は `restricted:` で拒否する |
| `--relay-url <URL>`          | `relay` タグで自身を指す URL として追加で認めるもの（複数指定可）                      |
| `--sync-frame-size <バイト>` | Negentropy のメッセージの上限（16 進数にする前。既定は 60,000）                        |

構造は次のとおり。

- 1 つのイベントループで動作する。受信メッセージの処理は `await` を含まないため、ほかの接続の処理と混ざらない。
- 送信データは接続ごとのキューに積み、接続ごとのタスクが順に送る。1 つの接続には「保存済み、`EOSE`、その後に届いたもの」の順で届く。
- 読み取りの遅い接続への送信待ちが 100,000 件たまったら、その接続を切断する。
- `Store` には形式、ID、署名を確認済みのイベントだけを渡す。

接続エンドポイントを 1 つにすることは仕様本文の MUST である。
本文から決まらないのは、エンドポイントのパス、拒否方法、`?` 以降の扱いである。
参照実装リレーは `/` でのみ受け付け、ほかのパスは 404 で拒否し、`?` 以降は無視する。

仕様本文から決まらない点は次のようにしている。
リレー本体が合わせる必要があるのは、テストが検証するものだけである。

- ID は、本文どおりの形式か、残りの制御文字を `\u00xx` と書いた形式の、どちらかで計算した値が一致すれば受け付ける（`docs/architecture.md` の「イベント ID の計算仕様」）。U+007F はどちらの形式でもそのまま入れるため、`\u007f` と書いて計算した ID は拒否する。
- 検証順序は、形式、ID、署名、保護タグ（`["-"]`）、保護されたイベントの埋め込み、期限、削除、保存しない kind、重複、置き換えである。設計は署名検証より先に重複を調べるため、署名だけが壊れた再送への応答はリレー本体と異なってよい。
- 要素の無いタグ `[]` は拒否する。本文は「タグは 1 つ以上の文字列の配列」と定義している。
- 本文が範囲を決めていない kind（45 から 999、40000 以上）は通常の kind として保存する。
- 古いバージョンが届いたら `OK` の true と `duplicate:` を返して破棄する。本文の true は受け付けを示すため、リレー本体はこれに合わせなくてよい。テストはこの `OK` の値を見ない。
- 削除済みイベントの再送は `OK` の false と `blocked:` で拒否する。
- NIP-01 に無い項目は残さない。
- 型の異なるフィルター、未知のフィルター条件、64 文字の小文字 16 進数でない `ids`、`authors`、`#e`、`#p` の値は `CLOSED` で拒否する。
- 空または 64 文字を超える購読 ID は `CLOSED` で拒否する。
- 拒否した `REQ` と同じ ID の以前の購読は終了させる。
- 読めないメッセージ（JSON でないもの、`NaN` を含むもの、バイナリなど）には `NOTICE` を返し、接続は閉じない。
- 1 MiB を超えるメッセージを受けたら接続を閉じる。
- 数値として解釈できない `expiration` は無いものとみなす。
- 最初の要素が `-` のタグが 1 つでもあれば、要素数によらず保護されたイベントとして拒否する（`docs/interop.md`）。

認証（NIP-42）：

- 認証を求める設定が無くても、接続の直後に challenge を送る。challenge は接続の間は変えない。
- `relay` タグは、`normalize_relay_url` で正規化した URL が、待ち受けている URL（`127.0.0.1` と `localhost`）か `--relay-url` の値と一致すれば受け付ける。
  `Host` ヘッダーは使わない。別のリレーに宛てた認証イベントを転用できてしまうためである。
- `created_at` は現在時刻の前後 600 秒まで受け付ける。
- `EVENT` で送られた kind 22242 は拒否する。
- `--auth-read-kinds` の kind を `kinds` に指定した要求は、認証していなければ `auth-required:` で拒否する。
  `kinds` に指定が無い要求は拒否せず、見せられないイベントを結果と配信から除く。`COUNT` と `NEG-OPEN` にも同じ規則を適用する。

消去の依頼（NIP-62）：

- 対象のイベントは、依頼と同じ公開鍵で、`created_at` が依頼以前のものである。同じ時刻を含む。
- 消去後は、保存していなかったものも含め、依頼以前の `created_at` を持つ同じ公開鍵のイベントを拒否する。
- 宛先が一致する gift wrap は、`created_at` によらず、その時点で保存しているものをすべて削除し、同じ ID の再送を拒否する。
  あとから届いた別の gift wrap は受け付ける。gift wrap の `created_at` は過去にずらされるため、時刻で拒否すると依頼より後の DM も拒否してしまう。
- 依頼そのものは保存する。このリレーを指さない依頼も、効果の無いイベントとして保存する。`relay` タグが無い依頼は拒否する。
- このリレーを指す依頼は、`--auth-required` や `--allow-pubkey` の対象であっても受け付ける。本文が、投稿者の状態によらず従うこと（MUST）を求めている。

同期（NIP-77）：

- 対象のイベントは `NEG-OPEN` の時点で確定する。フィルターの `limit` は `REQ` と同じ意味で適用する。
- 不正なメッセージには `NEG-ERR` の `invalid:` を、開いていない ID の `NEG-MSG` には `closed:` を返す。
- `created_at` が 2^64 - 1 のイベントは、Negentropy で表せないため対象から除く。

## 適合性テスト

対象を指定しなければ、参照実装リレーを空きポートで起動してテストする。
このとき、gift wrap（kind 1059）の投稿とクエリに認証を求める設定にする。

```sh
uv run pytest tools/conformance
```

別のリレーを対象にする場合は、`--relay-url` または環境変数 `RELAY_URL` で指定する。

```sh
uv run pytest tools/conformance --relay-url ws://127.0.0.1:7000
```

| オプション              | 意味                                                             |
| ----------------------- | ---------------------------------------------------------------- |
| `--relay-url <URL>`     | テスト対象。`RELAY_URL` より優先する                             |
| `--service-url <URL>`   | 対象リレーが自身の URL として設定している値。NIP-42 と NIP-62 の `relay` タグ、NIP-86 の認証の `u` タグに使う。環境変数 `RELAY_SERVICE_URL` でも指定できる。既定は接続先の URL |
| `--allow-remote`        | ループバックでない対象を許可する。指定しなければ接続前に終了する |
| `-m "not unspecified"`  | NIP 本文に基づくテストのみ実行する                               |
| `-m unspecified`        | 本文から決まらない動作のテストのみ実行する                       |
| `-m "nip(level='MUST')"` | 強さが MUST のテストのみ実行する                                |
| `-k <式>`               | テスト名で絞り込む                                               |

テストは対象リレーにイベントを書き込む。
テストごとに新しい鍵を使い、自身が作成したイベントにのみ一致する条件でクエリする。
そのため、データを永続化するリレーにも繰り返し実行できる。
書き込んだイベントは残る。

失敗したテストの出力には、そのテストの全接続が送受信したメッセージの一覧を、時刻と接続の番号を付けて載せる（`Captured 送受信したメッセージ call`）。
イベントは ID の先頭、kind、`created_at` だけに、長いメッセージは先頭の 300 文字だけに短縮する。
一覧は新しい順に数えて 5,000 件までとし、それより古いものは件数だけを載せる。

「届かない」ことは、同じイベントが届くはずの別の購読に届いた後、少し待っても来ないことで確認する。
非同期テスト 1 件は 30 秒でタイムアウトする。

対象リレーには、以下を受け付ける設定が必要である。

- 認証、Proof of Work、書き込み元の制限が無い。
- 短時間に連続して投稿してもレート制限にかからない。
- `created_at` が現在から 1000 秒ほど前のイベントを受け付ける。
- kind を制限しない。
- 2,000 文字のタグ値を受け付ける。
- 件数を概算しない（`COUNT` 応答に `approximate` を付けない）。
- 4,000 文字の `content` を持つイベントを 1,000 件連続して受け付ける。
- 500 件のクエリ結果を、読み取りの遅れた接続にも送り切る。
- 1 つの接続で 300 件のイベントを対象にした同期を行える（NIP-77 に対応する場合）。

認証（NIP-42）のテストだけは、認証を必須にしたリレーにも実行できる。

```sh
uv run python -m tools.refrelay --port 7000 --auth-required
uv run pytest tools/conformance/test_nip42.py --relay-url ws://127.0.0.1:7000
```

管理 API（NIP-86）と、招待コードまたはロールを使うメンバー管理（NIP-43）のテストには、対象リレーの `management.admins` にある公開鍵の秘密鍵が必要である。
環境変数 `RELAY_ADMIN_SECRET` に 16 進数で渡す。未設定なら、認証が無い場合の拒否を除いてスキップする。
テスト専用のリレーに、テスト専用の鍵を設定して実行する。運用中のリレーの管理者の鍵は使わない。

```sh
uv run python -c "from tools.nostr.event import Key; k = Key.random(); print(k.secret.hex(), k.pubkey)"
RELAY_ADMIN_SECRET=<1 つ目の値> uv run pytest tools/conformance/test_nip86.py tools/conformance/test_nip43.py --relay-url ws://127.0.0.1:7000 --service-url ws://relay.example/
```

`--service-url` には `server.public_url` に設定した値を渡す。
テストは、公開鍵、イベント、IP アドレスの禁止を取り除き、リレーの名前などを元の値に戻して終わる。kind 9321 は許可の一覧に残る。
NIP-43 のテストは、作った招待コード、ロール、メンバーを消して終わる。発行された kind 8000 と 8001 のイベントは残る。
このリレーは参加の成功を、接続元ごとに 10 分間に 10 回までに制限する。1 回の実行で 3 回参加するため、同じリレーに 10 分以内に 4 回続けて実行すると、参加のテストが `rate-limited:` で失敗する。

### 根拠と強さ

各テストには、根拠となる NIP と強さを marker で付与する（`@pytest.mark.nip("01", level="MUST")`）。
本文から決まらないものには `level` を付けず、`@pytest.mark.unspecified` を付ける。
`unspecified` のテストは、参照実装リレーとこのプロジェクトの設計で選んだ動作を検証する。
このテストだけが通らない場合、実装エラーとは限らない。
リレー本体の方針を変えるなら、テストと `docs/architecture.md` を合わせる。

表の「強さ」の意味は次のとおり。

- MUST、SHOULD：NIP の本文がその語を用いて求めている（否定形を含む）。
- 定義：本文がその語を使わずに動作や形式を定義している。marker では `DEFINITION`。
- 決まらない：本文から決まらない。本文の例に出てくるだけのものを含む。

NIP-29、42、62、77 のテストでは、対象リレーが推奨される動作（SHOULD）をしなくても失敗とせず、xfail として報告する。
理由は `-rx` を付けると表示される。

テストを追加したら、この表にも追加する。

### `tools/conformance/test_events.py`

| テスト | NIP | 強さ | 根拠 |
| --- | --- | --- | --- |
| `test_valid_event_gets_ok` | 01 | MUST | `EVENT` には `OK` を返す。受け付けたら 3 番目は true。4 番目は必ず付ける。 |
| `test_stored_event_is_returned_unchanged` | 01 | SHOULD | `REQ` には一致するイベントを返す。7 項目は投稿した値のまま。 |
| `test_id_with_escaped_and_verbatim_characters` | 01 | MUST | ID のシリアライズ規則。決められた 7 文字はエスケープし、ほかはそのまま入れる。本文の規則は `content` を名指ししているため、タグへの適用は解釈。 |
| `test_id_with_control_characters_is_verbatim` | 01 | MUST | 7 文字のほかは制御文字もそのままシリアライズに含める。一般の JSON ライブラリは `\u0001` と書くため、シリアライズを自前で実装しないと ID が一致しない。 |
| `test_id_with_control_characters_escaped_is_accepted` | 01 | 決まらない | 残りの制御文字を `\u00xx` と書いて計算した ID も受け付ける。本文の形式ではないが、他実装との相互運用性のためのこのリレーの判断（`docs/interop.md`）。 |
| `test_id_with_delete_character_escaped_is_rejected` | 01 | 決まらない | U+007F を `\u007f` と書いて計算した ID はどちらの形式にも合わないため拒否する。 |
| `test_kind_range_is_accepted` | 01 | 定義 | kind は 0 から 65535。40000 と 65535 を受け付ける義務までは書かれていないため、この 2 つは「決まらない」。 |
| `test_forged_event_is_rejected` | 01 | 定義 | ID はシリアライズの SHA-256、`sig` は `pubkey` の BIP-340 署名。一致しないものは受け付けず保存しない。拒否時の理由文の形式は MUST。 |
| `test_forged_event_reason_is_invalid` | 01 | 決まらない | 接頭辞の一覧と例にある `invalid:` を使う。どの接頭辞かは決まっていない。 |
| `test_duplicate_event` | 01 | 決まらない | 保存済みイベントに true と `duplicate:` を返すのは本文の例にあるだけである。 |
| `test_stored_id_with_other_content_gets_ok_false` | 01 | 決まらない | 保存済みの ID を宣言する別の内容を重複として受け付けない（`docs/architecture.md` の「イベントを受け取る流れ」）。本文は判定順序を決めていない。 |
| `test_uppercase_hex_is_rejected` | 01 | 決まらない | ID、公開鍵、署名は小文字の 16 進数と定義されるが、大文字の拒否までは書かれていない。`pubkey` と `sig` の場合は `id` が読めるので `OK` の false。`id` が大文字の場合は `NOTICE` でもよい。 |
| `test_broken_event_with_readable_id_gets_ok_false` | 01 | MUST | `EVENT` には `OK` を返す。`id` が 64 文字の小文字 16 進数として読めれば、項目の欠落や型エラーがあっても `OK` の false で拒否する。`NOTICE` は通さない。 |
| `test_broken_event_without_readable_id_is_refused` | 01 | 決まらない | `id` が無いか読めないイベントは `OK` の false か `NOTICE` で拒否する。 |
| `test_extra_fields_are_dropped` | 01 | 決まらない | NIP-01 に無い項目は受け付けたうえで残さない（`docs/architecture.md` の「データ保存（ストレージ）」）。 |
| `test_empty_tag_array_gets_a_reply` | 01 | MUST | `EVENT` には `OK` を返す。要素の無いタグを受け付けるかは問わない。 |
| `test_empty_tag_array_is_rejected` | 01 | 決まらない | タグは 1 つ以上の文字列の配列と定義されるが、`[]` の拒否までは書かれていない（`docs/interop.md` の「要素の無いタグ」）。 |
| `test_rejected_event_is_not_delivered` | 01 | 定義 | 受け付けなかったイベントは、保存も配信もしない。 |

### `tools/conformance/test_kinds.py`

| テスト | NIP | 強さ | 根拠 |
| --- | --- | --- | --- |
| `test_regular_events_are_all_stored` | 01 | 定義 | 通常の kind は、すべて保存されると期待される。kind 4 は当事者だけに返すリレーがある（NIP-04、NIP-42）ため、可能なら投稿者の鍵で認証してから読む。 |
| `test_newer_version_is_stored` | 01 | MUST | 置き換えできる kind とアドレスで指す kind は、最新の 1 件を保存する。クエリの結果に最新が含まれることを調べる。 |
| `test_older_version_does_not_displace_newer` | 01 | MUST | あとから古いバージョンが届いても、最新を保存し続ける。 |
| `test_only_newest_version_is_returned` | 01 | SHOULD | クエリには最新の 1 件だけを返す。届く順序の両方を調べる。 |
| `test_same_timestamp_keeps_lowest_id` | 01 | SHOULD | `created_at` が同じなら ID の小さいほうを残す。本文は置き換えできる kind について書くので、アドレスで指す kind の分は「決まらない」。 |
| `test_replaceable_is_per_pubkey_and_kind` | 01 | MUST | 置き換えできる kind の組は、公開鍵と kind。 |
| `test_addressable_is_per_d_value` | 01 | MUST | アドレスで指す kind の組は、kind、公開鍵、`d` タグの値。組ごとの最新が含まれることを調べ、古いバージョンが返らないことは調べない。 |
| `test_missing_d_tag_is_empty_value` | 01 | 決まらない | `d` タグが無いもの、値が無いものは、値が空のものと同じ組にする。 |
| `test_only_first_d_tag_counts` | 01 | 決まらない | `d` タグが複数あるときは、最初の値を使う。 |
| `test_old_version_is_not_returned_by_id` | 01 | 決まらない | 本文は古いバージョンを残してもよい（MAY）とする。破棄するのは `docs/architecture.md` の「データ保存（ストレージ）」の規則。 |
| `test_ephemeral_is_delivered_but_not_stored` | 01 | SHOULD | 保存しない kind は保存を期待されない（定義）。新しいイベントは購読に送る（SHOULD）。 |
| `test_ephemeral_without_listener_gets_ok` | 01 | MUST | 聞き手がいなくても `OK` を返す。本文の例にある `mute:` の false も許す。 |

### `tools/conformance/test_req.py`

| テスト | NIP | 強さ | 根拠 |
| --- | --- | --- | --- |
| `test_no_match_gets_eose` | 01 | MUST | 最初のクエリが終わったら `EOSE` を送る。一致が無くても同じ。 |
| `test_ids` | 01 | 定義 | `ids` は、ID がどれかに一致する。 |
| `test_authors` | 01 | 定義 | `authors` は、公開鍵がどれかに一致する。 |
| `test_kinds` | 01 | 定義 | `kinds` は、kind がどれかに一致する。 |
| `test_tag_filter` | 01 | 定義 | `#x` は、タグの値と条件の値が 1 つでも共通なら一致する。 |
| `test_tag_names_are_case_sensitive` | 01 | 定義 | インデックスの対象は `a` から `z` と `A` から `Z`。大文字と小文字は別の名前。 |
| `test_tag_values_are_exact` | 01 | 定義 | 値は同じものだけに一致する。前方一致や大文字小文字の違いは一致しない。 |
| `test_unusual_tag_values` | 01 | 定義 | タグ値は任意の文字列。空、長い値、改行を含む値でも検索できる。 |
| `test_only_first_tag_value_is_indexed` | 01 | 定義 | インデックスの対象にするのは、タグの最初の値だけ。 |
| `test_since_and_until` | 01 | 定義 | `since <= created_at <= until`。両端を含む。 |
| `test_conditions_are_and` | 01 | 定義 | 1 つのフィルターの条件は、すべて満たすものだけが一致する。 |
| `test_multiple_filters_are_or` | 01 | 定義 | `REQ` の複数のフィルターは、どれかに一致すればよい。 |
| `test_overlapping_filters_return_once` | 01 | 決まらない | 複数のフィルターに一致しても 1 回だけ返す（`docs/architecture.md` の「購読インデックス」）。 |
| `test_empty_list_matches_nothing` | 01 | MUST | 空の配列はどのイベントにも一致しない（MUST NOT）。条件なしと扱わない（MUST NOT）。 |
| `test_empty_list_filter_does_not_block_others` | 01 | 定義 | 一致しないフィルターがあっても、ほかのフィルターは働く。 |
| `test_limit_returns_newest_in_order` | 01 | SHOULD | `limit` があれば、新しい順に n 件を返す。 |
| `test_limit_ties_are_ordered_by_id` | 01 | SHOULD | `created_at` が同じなら、ID の小さいものを先にする。 |
| `test_limit_larger_than_matches` | 01 | SHOULD | 一致が `limit` より少なければ、あるだけ返す。 |
| `test_limit_applies_to_each_filter` | 01 | 定義 | `limit` はフィルターの属性なので、フィルターごとに数える。 |
| `test_order_without_limit` | 01 | 決まらない | 本文が順序を決めているのは `limit` があるとき。無いときも新しい順にする。 |
| `test_limit_zero_returns_no_stored_events` | 01 | MUST | `limit: 0` は保存済みを返さず（MUST NOT）、`EOSE` を送り、購読を続ける（MUST）。 |
| `test_events_arriving_during_query_follow_eose` | 01 | SHOULD | `EOSE` は保存済みの終わりと新しく届いたものの始まり（定義）。読むのを止めてクエリを長引かせ、その間に保存済みより古い `created_at` のイベントを投稿する。`limit` 付きの結果（新しい順、SHOULD）に混ざらず、`EOSE` のあとに届くこと（SHOULD）を調べる。クエリが先に終わる実装では、混ざりは見つからない。 |

### `tools/conformance/test_live.py`

| テスト | NIP | 強さ | 根拠 |
| --- | --- | --- | --- |
| `test_new_event_is_delivered_after_eose` | 01 | SHOULD | `EOSE` のあとに届いた一致するイベントは、購読に送る。同じ接続と別の接続の両方。 |
| `test_non_matching_event_is_not_delivered` | 01 | 定義 | 配信にもフィルターを当てる。 |
| `test_since_and_until_apply_to_new_events` | 01 | 定義 | `since` と `until` は、あとから届くイベントにも当てる。 |
| `test_close_stops_delivery` | 01 | 定義 | `CLOSE` のあと、その購読には送らない。 |
| `test_same_subscription_id_replaces` | 01 | 定義 | 同じ購読 ID の `REQ` は、前の購読を置き換える。 |
| `test_subscriptions_are_delivered_separately` | 01 | MUST | `EVENT` は、`REQ` で作った購読の ID を付けて送る。 |
| `test_subscription_ids_are_per_connection` | 01 | MUST | 購読 ID は接続ごとに別々に扱う。 |
| `test_overlapping_filters_deliver_once` | 01 | 決まらない | 複数のフィルターに一致しても 1 回だけ配信する（`docs/architecture.md` の「購読インデックス」）。 |
| `test_limit_is_ignored_after_initial_query` | 01 | MUST | `limit` は最初のクエリだけに効き、そのあとは無視する。 |
| `test_tag_subscription_receives_new_events` | 01 | SHOULD | タグの条件の購読にも、新しいイベントを送る。 |
| `test_close_unknown_subscription_is_harmless` | 01 | 決まらない | 開いていない購読の `CLOSE` は、何も起こさない。 |

### `tools/conformance/test_malformed.py`

| テスト | NIP | 強さ | 根拠 |
| --- | --- | --- | --- |
| `test_connection_survives_garbage` | 01 | 決まらない | 読めない入力のあとも、同じ接続でクエリと投稿ができる。 |
| `test_garbage_gets_notice` | 01 | 決まらない | 読めない入力に `NOTICE` で応答する。本文は `NOTICE` の使い方を決めていない。 |
| `test_truncated_req_gets_notice_or_closed` | 01 | 決まらない | 途中で切れた `REQ` には `NOTICE` か、読めた購読 ID を付けた `CLOSED` で応答する。全体を読んでから拒否する実装と、読めた ID で拒否する実装のどちらも通す。 |
| `test_lone_surrogate_content_is_not_accepted` | 01 | 決まらない | 孤立サロゲート（lone surrogate）は UTF-8 にできないため受け付けない。`id` は読めるため `OK` の false で応答する。 |
| `test_valid_subscription_ids` | 01 | 定義 | 購読 ID は空でない 64 文字までの任意の文字列。 |
| `test_invalid_subscription_id_gets_eose_or_closed` | 01、45 | MUST | `REQ` や `COUNT` を拒否するときは `CLOSED` を返す。空や長すぎる購読 ID を拒否するかは問わないが、`NOTICE` は通さない。 |
| `test_invalid_subscription_id_is_refused` | 01 | 決まらない | 空や長すぎる購読 ID の `REQ` は `CLOSED` で拒否する。拒否するかどうかは本文から決まらない。NIP-11 の `max_subid_length` があればそれを超える長さで調べる。 |
| `test_bad_filter_gets_eose_or_closed` | 01、45 | MUST | `REQ` や `COUNT` を拒否するときは `CLOSED` を返す。型の異なるフィルターを拒否するかは問わない。 |
| `test_bad_filter_is_refused` | 01 | 決まらない | 型や範囲の異なるフィルターと、64 文字の小文字 16 進数でない `ids`、`authors`、`#e`、`#p` の値は `CLOSED` で拒否し、購読を作成しない。 |
| `test_burst_of_unreadable_messages_is_answered_with_their_ids` | 01、45 | MUST | `REQ` と `COUNT` の拒否には `CLOSED`、`EVENT` には `OK` を返す。解析できないものを続けて 180 件送っても、購読 ID かイベント ID を付けて応答する。レート制限の理由で拒否する場合も同じである。 |
| `test_refused_req_ends_previous_subscription` | 01 | 決まらない | 拒否した `REQ` と同じ ID の以前の購読は終了する。`CLOSED` を受け取った側が閉じたと扱うため。 |
| `test_unknown_filter_element_is_refused` | 01 | 決まらない | 未知のフィルター条件（未知の項目、`search`、2 文字以上のタグ名）を含むフィルターは `CLOSED` で拒否する（`docs/architecture.md` の「クエリの流れ（`REQ`）」）。`search` は `supported_nips` に 50 があるリレーではスキップする。 |
| `test_uppercase_hex_in_filter_is_refused` | 01 | 決まらない | フィルター値は小文字の 16 進数と定められている。大文字の値は `CLOSED` で拒否する（`docs/architecture.md` の「クエリの流れ（`REQ`）」）。 |
| `test_oversized_message_does_not_stop_relay` | 01 | 決まらない | 大きすぎるメッセージは拒否するか接続を閉じる。その後も新しい接続は使える。 |
| `test_other_path_is_not_accepted` | 01 | MUST | パスで動作が変わらないリレーは 1 つのエンドポイントだけで接続を受ける。どのパスにするかと拒否方法は問わない。 |

### `tools/conformance/test_nip09.py`

| テスト | NIP | 強さ | 根拠 |
| --- | --- | --- | --- |
| `test_deletion_by_author_removes_events` | 09 | SHOULD | 依頼と同じ公開鍵の、指されたイベントを消すか、公開をやめる。 |
| `test_deletion_by_other_author_is_ignored` | 09 | SHOULD | 消すのは、依頼と同じ公開鍵のイベントだけ。 |
| `test_deletion_request_is_stored_and_delivered` | 09 | SHOULD | 削除の依頼そのものは公開し続ける。 |
| `test_deleted_event_is_not_published_again` | 09 | SHOULD | 消したイベントがもう一度届いても公開しない。再送についての明文は無く、「公開をやめる」から導いた読み。 |
| `test_deleted_event_gets_ok_false` | 09 | 決まらない | 消したイベントの再送を `OK` の false で拒否する（`docs/architecture.md` の「データ保存（ストレージ）」）。 |
| `test_event_referenced_before_arrival_is_not_published` | 09 | SHOULD | 依頼より後に届いた、指されたイベントも公開しない。依頼が先に届く場合の明文は無く、導いた読み。 |
| `test_deletion_by_other_before_arrival_does_not_block` | 09 | SHOULD | ほかの公開鍵の依頼は、あとから届くイベントに効かない。 |
| `test_deletion_of_deletion_has_no_effect` | 09 | 定義 | 削除の依頼を削除の依頼で指しても、効果は無い。 |
| `test_a_tag_removes_addressable` | 09 | SHOULD | `a` タグは、依頼の `created_at` までのすべてのバージョンを指す。 |
| `test_a_tag_blocks_older_versions_only` | 09 | SHOULD | 依頼より古いバージョンは公開せず、新しいバージョンは受け付ける。 |
| `test_a_tag_keeps_newer_version` | 09 | SHOULD | 依頼の `created_at` より新しい保存済みのバージョンは残す。 |
| `test_a_tag_includes_same_timestamp` | 09 | 決まらない | 依頼と同じ `created_at` のバージョンも消す。本文の「up to」が端を含むかは決まらない。 |
| `test_a_tag_removes_replaceable` | 01、09 | SHOULD | 置き換えできる kind は `<kind>:<pubkey>:` で指す（NIP-01 の `a` タグ）。 |
| `test_a_tag_of_other_author_is_ignored` | 09 | SHOULD | `a` タグの公開鍵が依頼と違えば消さない。 |
| `test_odd_deletion_tags_get_ok` | 01、09 | MUST | 読めない指し方の依頼にも `OK` を返し、ほかのイベントは消さない。 |

### `tools/conformance/test_nip11.py`

| テスト | NIP | 強さ | 根拠 |
| --- | --- | --- | --- |
| `test_information_document` | 11 | SHOULD | `Accept: application/nostr+json` の GET に、JSON の文書を返す。 |
| `test_cors_headers_are_present` | 11 | MUST | `Access-Control-Allow-Origin`、`-Headers`、`-Methods` を送る。値は問わない。 |
| `test_cors_allows_any_origin` | 11 | 決まらない | `Access-Control-Allow-Origin` を `*` にする。本文は値を決めていない。 |
| `test_content_type` | 11 | 決まらない | 応答の `Content-Type` を `application/nostr+json` にする。 |
| `test_field_types` | 11 | 定義 | どの項目も省ける。あるものは決められた型にする。`self` は 32 バイトの 16 進数（MUST）、`software` は URL（MUST）。 |
| `test_supported_nips` | 11 | 決まらない | 既定で有効な NIP のうち、01、09、11、40、45 を公表する（`docs/architecture.md` の「対応する NIP」）。 |
| `test_same_uri_serves_websocket` | 11 | 定義 | 情報の文書と WebSocket は、同じ URI で受ける。 |

### `tools/conformance/test_nip40.py`

| テスト | NIP | 強さ | 根拠 |
| --- | --- | --- | --- |
| `test_already_expired_event_is_dropped` | 40 | SHOULD | 投稿された時点で期限を過ぎているイベントは破棄する。 |
| `test_future_expiration_is_accepted` | 40 | 定義 | 期限の前のイベントは、ふつうに保存して配信する。 |
| `test_expired_event_is_not_sent` | 40 | SHOULD | 保存したあとに期限を過ぎたイベントは返さない（SHOULD NOT）。 |
| `test_expired_event_resent_gets_ok_false` | 40 | SHOULD | 期限を過ぎてから再送されたイベントは、期限切れの投稿なので破棄する。保存が残っていても、重複として true を返さない。 |
| `test_expired_event_is_not_counted` | 40、45 | 決まらない | 期限を過ぎたイベントは `COUNT` に数えない。本文は送らないことだけを定める。 |
| `test_expired_ephemeral_is_dropped` | 40 | SHOULD | 保存しない kind でも、期限切れの投稿は破棄する。 |
| `test_ephemeral_with_future_expiration_is_not_stored` | 40 | 定義 | 期限は、保存しない kind の扱いを変えない。 |
| `test_unreadable_expiration_is_ignored` | 40 | 決まらない | 数として読めない `expiration` は、無いものとする。 |

### `tools/conformance/test_nip42.py`

NIP-11 の `supported_nips` に 42 が無いリレーではすべてスキップする。
接続後 1 秒以内に challenge が届かなければ、gift wrap のクエリと保護されたイベントの投稿を送って challenge を促し、それでも届かなければスキップする。
認証を求める要求はリレーごとに異なるため、4 種類の要求（gift wrap のクエリ、`COUNT`、投稿と、保護されたイベントの投稿）を試し、結果が認証で変わらないものはスキップする。

| テスト | NIP | 強さ | 根拠 |
| --- | --- | --- | --- |
| `test_challenge_comes_first_when_auth_is_required` | 11、42 | MUST | `auth_required` が true なら、クライアントが何も送らなくても、接続の直後に challenge を送る。false のリレーではスキップする。 |
| `test_valid_auth_is_accepted` | 42 | 定義 | `AUTH` には `OK` を返す（MUST）。検証に通るイベントなら true。 |
| `test_invalid_auth_gets_ok_false_and_changes_nothing` | 01、42 | MUST | 検証項目（kind、`created_at`、challenge、リレーの URL）と署名のどれかが合わなければ認証しない。本文の must は小文字。`created_at` の許容範囲は約 10 分が例示されているだけなので、1 日ずらした値で調べる。前後で gift wrap のクエリの結果が変わらないことも調べる。 |
| `test_auth_required_is_not_answered_after_auth` | 42 | 定義 | `auth-required:` は、まだ認証していないクライアントに使う。認証後は、接続が続く間、同じ要求に使わない。`restricted:` で拒否するのは構わない。 |
| `test_all_authenticated_pubkeys_count` | 42 | MUST | 1 つの接続で複数の公開鍵が認証したら、すべてを認証済みとして扱う。2 つの鍵で認証した接続の結果が、それぞれの鍵だけで認証した接続の結果と同じになることを調べる。 |
| `test_auth_event_is_never_sent_to_clients` | 42 | MUST | kind 22242 をどのクライアントにも配信しない。`AUTH` で送ったものと `EVENT` で送ったものの両方を調べる。 |

### `tools/conformance/test_nip43.py`

`supported_nips` に 43 が無いリレーではすべてスキップする。
招待コードかロールを使うテストは、`supported_nips` に 86 が無いリレーと、管理者の秘密鍵を渡していない場合もスキップする。

| テスト | NIP | 強さ | 根拠 |
| --- | --- | --- | --- |
| `test_published_events_are_signed_by_self` | 43 | MUST | kind 13534、33534、8000、8001 は、NIP-11 の `self` の公開鍵で署名し、`-` タグを付ける。 |
| `test_member_joins_and_leaves` | 43 | 定義 | 正しい招待コードで参加し、離脱できる。メンバー一覧の更新は SHOULD、8000 と 8001 の発行は MAY だが、このリレーは必ず行う。 |
| `test_repeated_requests_are_duplicates` | 43 | 決まらない | 参加済みの公開鍵の申請に true と `duplicate:` を返すのは、本文の例にあるだけである。離脱にも同じ形を使う（`docs/interop.md`）。 |
| `test_wrong_claim_is_restricted` | 43 | SHOULD | 誤った招待コードは `restricted: ` で拒否する。一覧に載せない。 |
| `test_request_with_a_wrong_time_is_refused` | 43 | MUST | `created_at` は現在の前後数分とする。前後 1 時間ずらしたものを拒否する。 |
| `test_request_without_a_required_tag_is_refused` | 43 | MUST | 参加の申請には `claim` タグ、離脱の申請には `-` タグが必要である。 |
| `test_request_needs_authentication_of_its_author` | 43 | 決まらない | 申請した公開鍵の認証を求める（`docs/interop.md`）。 |
| `test_requests_are_not_shown_to_others` | 43 | 決まらない | 招待コードを含む申請を、保存も配信もしない（`docs/interop.md`）。 |
| `test_kinds_of_the_relay_are_refused_from_users` | 43 | 決まらない | リレーが発行する kind を利用者から受け付けない（`docs/interop.md`）。 |
| `test_roles_are_defined_and_assigned` | 43、86 | 定義 | 管理 API で作ったロールの定義を発行し、割り当てをメンバー一覧に載せる。 |
| `test_claims_are_listed_until_deleted` | 86 | 定義 | 招待コードを追加し、一覧に載せ、消す。 |

### `tools/conformance/test_nip45.py`

| テスト | NIP | 強さ | 根拠 |
| --- | --- | --- | --- |
| `test_count` | 45 | 定義 | `["COUNT", id, {"count": n}]` で件数を返す。 |
| `test_count_zero` | 45 | 定義 | 一致が無ければ 0。 |
| `test_count_with_multiple_filters` | 45 | 定義 | 複数のフィルターは OR で、1 つの件数にまとめる。重なりは 1 回。 |
| `test_count_with_tag_filter` | 45 | 定義 | フィルターは NIP-01 と同じ。 |
| `test_hll_equals_independent_implementation` | 45 | 定義 | `hll` が、本文だけから独立に書いた計算（`tools/nostr/hll.py`）と完全に一致する。本文が挙げる代表的なフィルターと、アドレス、文字列の値を、16 通りの `offset` すべてで調べる。`hll` は任意の項目なので、付けないリレーでは件数だけを確認してスキップする（下の 2 つも同じ）。 |
| `test_hll_offset_comes_from_the_first_tag_condition` | 45 | 定義 | タグ条件が 2 つあるとき、先に書かれた条件の値で `offset` が決まる。 |
| `test_hll_of_nothing_is_all_zero` | 45 | 定義 | 一致が無ければ、レジスタはすべて 0。 |
| `test_count_ignores_limit` | 45 | 決まらない | `limit` は件数に効かせない。 |
| `test_count_excludes_replaced_and_deleted` | 09、45 | 決まらない | 置き換えや削除で公開をやめたイベントは数えない。NIP-45 は置き換えと削除に触れていない。 |
| `test_count_does_not_subscribe` | 45 | 決まらない | `COUNT` は購読を作らない。 |
| `test_bad_count_is_closed` | 45 | 決まらない | 型の違うフィルターの `COUNT` を拒否する。拒否するときに `CLOSED` を使うのは MUST。 |

### `tools/conformance/test_nip50.py`

NIP-11 の `supported_nips` に 50 が無いリレーではすべてスキップする。参照実装リレーも対応していない。
インデックスに追加されるまでの遅延を許すため、投稿したイベントが見つかるまで最大 5 秒待ってから調べる。

| テスト | NIP | 強さ | 根拠 |
| --- | --- | --- | --- |
| `test_search_matches_content` | 50 | SHOULD | 検索文字列をイベントの `content` と照合する。 |
| `test_search_combines_with_other_conditions` | 50 | 定義 | `kinds`、`ids` などと併用できる。すべての条件に一致するものだけを返すのは NIP-01 のフィルター定義。 |
| `test_unsupported_extension_is_ignored` | 50 | SHOULD | 未対応の `key:value` 拡張は無視する。 |
| `test_all_words_are_required_as_substrings` | 50 | 決まらない | 空白（全角を含む）で区切った語をすべて部分文字列として含むものが一致する（`docs/architecture.md` の「全文検索」）。 |
| `test_width_case_and_combining_marks_are_folded` | 50 | 決まらない | 大文字と小文字、全角と半角、濁点結合の違いを区別しない。 |
| `test_limit_keeps_last_stored_first` | 50 | 決まらない | 保存の新しい順に返し、`limit` もその順で数える。本文は関連度順を SHOULD とし、決定方法は実装に任せている。 |
| `test_search_with_limit_zero_is_closed_or_delivers_new_events` | 01、50 | MUST | `limit: 0` の購読は、`EOSE` の後に届いた一致するイベントのために続ける。応じられない `REQ` には `CLOSED` を返す。どちらでもよい。 |
| `test_search_does_not_deliver_new_events` | 50 | 決まらない | `EOSE` の後に届いたイベントは、検索フィルターに一致しても配信しない。混在するほかのフィルターは配信する（`docs/interop.md`）。 |
| `test_deleted_event_is_not_found` | 09、50 | 決まらない | 削除で公開を停止したイベントは検索でも返さない。NIP-50 は削除に触れていない。 |
| `test_search_without_words_applies_other_conditions` | 50 | 決まらない | 語の無い検索は検索条件が無いものとして扱う。 |
| `test_count_with_search_is_closed` | 45、50 | 決まらない | `COUNT` と `search` の組み合わせは拒否する。拒否時に `CLOSED` を使うのは MUST。 |
| `test_bad_search_is_closed` | 50 | 決まらない | 文字列でない `search` と長すぎる `search` は `CLOSED` で拒否する。 |

### `tools/conformance/test_nip29.py`

NIP-11 の `supported_nips` に 29 が無いリレーと、誰でもグループを作成できる設定ではないリレーでは、すべてスキップする。
どちらの利用者も、challenge が届けば認証してから操作する。
状態のイベント（39000 番台）はまとめて遅れて発行されることを許し、最大 5 秒待つ。

| テスト | NIP | 強さ | 根拠 |
| --- | --- | --- | --- |
| `test_state_is_signed_by_the_relay_and_kept_as_one` | 29 | MUST | 39000 番台は NIP-11 の `self` の鍵だけで作り、グループごとに 1 件だけにする。 |
| `test_state_signed_by_others_is_refused` | 29 | SHOULD | ほかの人が署名した 39000 番台を受け付けない。`OK` の値ではなく、保存されないことを調べる。 |
| `test_only_members_can_write_to_a_restricted_group` | 29 | 定義 | `restricted` のグループに書き込めるのはメンバーだけである。`closed` でなければ参加の申請を受け付ける。 |
| `test_joining_twice_is_a_duplicate` | 29 | MUST | メンバーの参加申請は `duplicate:` で拒否する。 |
| `test_latest_put_or_remove_tells_the_membership` | 29 | 定義 | 9000 と 9001 のうち新しいものが、メンバーかどうかを表す。39002 とも一致する。 |
| `test_closed_group_admits_only_those_with_an_invite` | 29 | 定義 | `closed` のグループは、招待コードの無い申請を受け付けない。9009 のコードを付ければ受け付ける。 |
| `test_messages_of_a_private_group_are_only_for_members` | 29 | 定義 | `private` のグループのイベントを読めるのはメンバーだけである。購読への配信も、参加と除外に従う。 |
| `test_metadata_of_a_hidden_group_is_only_for_members` | 29 | SHOULD | `hidden` のグループの公開情報を、メンバー以外に返さない。 |
| `test_moderation_by_others_is_refused` | 29 | SHOULD | 権限の無い人の管理操作を拒否する。 |
| `test_deleted_message_is_gone` | 29 | 定義 | 9005 で指定したイベントを返さない。 |
| `test_unknown_references_and_late_messages_are_refused` | 29 | SHOULD | リレーに無いイベントへの `previous` と、何日も前の時刻のイベントを拒否する。 |
| `test_parent_must_exist_and_have_no_cycle` | 29 | MUST | 存在しない親と循環を拒否する。親の 39000 は子を `child` で示し、子が欠けた 9002 は拒否する。 |

### `tools/conformance/test_nip62.py`

NIP-11 の `supported_nips` に 62 が無いリレーではすべてスキップする。
消去が非同期に進む実装を許すため、イベントが無くなるまで最大 5 秒待つ。
依頼そのものを保存するかはリレーに任されている（MAY）ため、kind 62 が返っても無視する。
依頼への `OK` の値と、依頼と同じ `created_at` のイベントの扱いは調べない。

| テスト | NIP | 強さ | 根拠 |
| --- | --- | --- | --- |
| `test_vanish_removes_every_event_of_the_author` | 62 | MUST | 自身の URL か `ALL_RELAYS` が `relay` タグにあれば、その公開鍵のイベントをすべて削除する。削除の依頼（kind 5）も含む。 |
| `test_removed_events_cannot_come_back` | 62 | MUST | 削除したイベントの再送を、保存も配信もしない。kind 5 で削除済みだったイベントも、kind 5 が消えたあとに戻らない。 |
| `test_events_newer_than_the_request_are_kept` | 62 | 定義 | 対象は依頼の `created_at` までのイベントである。 |
| `test_events_of_other_authors_are_kept` | 62 | 定義 | 対象は依頼と同じ公開鍵のイベントである。`p` タグや `e` タグで指すだけのイベントは残す。 |
| `test_request_that_does_not_name_this_relay_removes_nothing` | 62 | 定義 | 別のリレーを指す依頼、小文字の `all_relays`、`relay` タグの無い依頼では削除しない。依頼を受け付けるかは問わない。 |
| `test_deleting_the_request_does_not_undo_it` | 62 | 定義 | 依頼を kind 5 で指しても効果は無い。 |
| `test_gift_wraps_for_the_author_are_removed` | 59、62 | SHOULD | その公開鍵を `p` タグで指す gift wrap を削除する。ほかの宛先のものは残す。可能なら宛先の鍵で認証してから読む。gift wrap を受け付けないリレーではスキップする。 |

### `tools/conformance/test_nip67.py`

NIP-11 の `supported_nips` に 67 が無いリレーではすべてスキップする。参照実装リレーも対応していない。
どのテストも、`auth` のヒントが付いていれば、それより前に challenge が届いていること（MUST）を調べる。`auth` を付けるかどうかは問わない。

| テスト | NIP | 強さ | 根拠 |
| --- | --- | --- | --- |
| `test_finish_is_sent_only_with_every_match` | 67 | 定義 | `finish` は一致する保存済みイベントをすべて送ったこと、`more` は送っていないものがあることを表す。省略は許す。 |
| `test_finish_is_sent_when_matches_are_fewer_than_limit` | 67 | 決まらない | 一致が `limit` より少なければ `finish` を付ける。本文はヒントを付けることを MAY としている。 |
| `test_exactly_limit_matches_are_finished` | 67 | 決まらない | 一致が `limit` と同数なら `finish`、1 件多ければ `more` を付ける。本文の動機にある例で、付けるかどうかは MAY。閲覧を制限するリレーは、読めないイベントを含み得る範囲で `more` を付けないことがあるため、`kinds` で kind 1 だけに絞る。NIP-29 に対応するリレーでは、kind 1 の範囲にも読めないイベントがあり得るため、スキップする。 |
| `test_capped_limit_is_not_finished` | 67 | 定義 | 要求した `limit` をリレーの上限で切り詰めたときに `finish` を付けない。`until` でさかのぼり、`finish` までに全件が届くことも調べる。NIP-11 の `max_limit` が無いか 1,000 を超えるリレーではスキップする。 |
| `test_limit_zero_is_not_finished_while_events_are_stored` | 67 | 定義 | `limit: 0` では一致する保存済みイベントを送らないので、`finish` を付けない。 |
| `test_hint_does_not_stop_delivery` | 01、67 | 定義 | ヒントは保存済みイベントだけを対象とし、新しいイベントの配信に影響しない。 |

### `tools/conformance/test_nip70.py`

テストは認証を行わないため、NIP-42 認証に対応するリレーでも保護されたイベントは拒否されるはずである。

| テスト | NIP | 強さ | 根拠 |
| --- | --- | --- | --- |
| `test_protected_event_is_rejected` | 70 | MUST | `["-"]` を含むイベントを拒否する。保護タグ（`["-"]`）がどの位置にあっても同様。拒否したものは保存しない。 |
| `test_protected_event_is_not_delivered` | 70 | MUST | 拒否したイベントは配信しない。保存しない kind でも同様。 |
| `test_repost_embedding_protected_event_is_rejected` | 18、70 | SHOULD | 保護されたイベントを `content` に埋め込んだリポスト（kind 6 と 16）を拒否する。 |
| `test_repost_without_protected_event_is_accepted` | 18、70 | 定義 | 本文が空のリポストと、保護されていないイベントを埋め込んだリポストは対象ではない。 |
| `test_other_tags_do_not_protect` | 70 | 定義 | 保護タグは最初の要素が `-` のタグである。ほかの位置の `-` や `-` で始まる別名は保護タグではない。 |
| `test_protected_event_reason_tells_whether_auth_helps` | 42、70 | 決まらない | 理由文の接頭辞に `blocked:` を使う。`supported_nips` に 42 があるリレーでは、認証した本人から受け付ける場合の `auth-required:` も認める。 |
| `test_tag_with_more_elements_also_protects` | 70 | 決まらない | 後ろに要素が続くタグも保護タグとみなす（`docs/interop.md`）。本文の形式は要素が 1 つの `["-"]` である。 |
| `test_support_is_announced` | 11、70 | 決まらない | 拒否のみのリレーも、`nips.nip70` が有効なら `supported_nips` に 70 を載せる（`docs/architecture.md` の「対応する NIP」）。 |

### `tools/conformance/test_nip86.py`

`supported_nips` に 86 が無いリレーと、管理者の秘密鍵を渡していない場合はスキップする。

| テスト | NIP | 強さ | 根拠 |
| --- | --- | --- | --- |
| `test_request_without_authorization_gets_401` | 86 | SHOULD | `Authorization` が無ければ 401 を返す。 |
| `test_key_of_a_stranger_gets_401` | 86 | SHOULD | `Authorization` が無効なら 401 を返す。管理者でない公開鍵を無効とみなす。 |
| `test_event_that_fails_a_check_gets_401` | 98 | MUST | kind、`created_at`、`u`、`method` を確認する。 |
| `test_payload_tag_is_required` | 86 | 定義 | NIP-98 では任意の `payload` タグを必須とする。本文と違うハッシュも拒否する。 |
| `test_forged_signature_gets_401` | 98 | 定義 | 認証イベントは、公開鍵の持ち主が署名したものである。 |
| `test_authorization_event_can_be_used_once` | 98 | 決まらない | 使った認証イベントを再び受け付けない（`docs/interop.md`）。 |
| `test_supported_methods_are_listed_without_itself` | 86 | 定義 | ほかの対応するメソッドの名前をすべて返す。 |
| `test_banned_pubkey_cannot_publish` | 86 | 定義 | 公開鍵を禁止し、一覧に理由と一緒に載せる。取り除けば投稿できる。 |
| `test_banned_event_is_refused` | 86 | 定義 | イベントを禁止し、取り除けば受け付ける。 |
| `test_ban_and_allow_exclude_each_other` | 86 | SHOULD | 禁止すると許可の一覧から取り除き、許可すると禁止の一覧から取り除く。取り除く操作は、もう一方の一覧に加えない。 |
| `test_disallowed_kind_is_refused` | 86 | 定義 | kind を禁止し、許可すると受け付ける。 |
| `test_blocked_address_is_listed_until_unblocked` | 86 | 定義 | IP アドレスを禁止の一覧に加え、取り除く。文書用のアドレスを使い、接続の拒否は確認しない。 |
| `test_changed_information_is_returned` | 86、11 | 定義 | 名前、説明、アイコンの変更が NIP-11 リレー情報に反映される。 |

### `tools/conformance/test_nip77.py`

NIP-11 の `supported_nips` に 77 が無いリレーではすべてスキップする。
本文は大文字の MUST を使っていないため、メッセージの形式と、差分が正しく求まることを「定義」として調べる。
往復の回数、範囲の分け方、メッセージの大きさ、フィルターの `limit` の扱い、削除済みや期限切れのイベントの扱いは調べない。
仕様は同じ差分が重複して見つかることを認めているため、集合として比較する。

| テスト | NIP | 強さ | 根拠 |
| --- | --- | --- | --- |
| `test_differences_are_found` | 77 | 定義 | クライアントは、手元だけにある ID とリレーだけにある ID を知る。空の集合、同じ集合、すべての `created_at` が同じ集合（ID の接頭辞で区切る）を含む。 |
| `test_client_may_limit_its_message_size` | 77 | 定義 | クライアントが小さいメッセージに分けて送っても、差分が正しく求まる。 |
| `test_filter_selects_the_events_to_compare` | 01、77 | 定義 | 対象は `NEG-OPEN` のフィルターに一致するイベントである。フィルターは NIP-01 と同じ。 |
| `test_syncs_on_one_connection_are_independent` | 77 | 定義 | 1 つの接続の複数の同期を、ID で区別する。 |
| `test_opening_an_open_id_again_replaces_the_sync` | 77 | 定義 | 開いている ID の `NEG-OPEN` は、前の同期を閉じて置き換える。 |
| `test_sync_ids_and_subscription_ids_are_separate` | 77 | 定義 | 同期の ID と `REQ` の購読 ID は別の名前空間である。同じ ID の `NEG-CLOSE` と `CLOSE` は互いに影響しない。 |
| `test_unknown_protocol_version_gets_the_supported_version` | 77 | SHOULD | 扱えないバージョンのメッセージには、対応する最も高いバージョンを 1 バイトで返す。本文の should は小文字。 |
| `test_connection_survives_a_malformed_sync` | 77 | 決まらない | 不正なメッセージやフィルターには `NEG-ERR` か `NOTICE` で応答し、同じ接続で同期を続けられる。`NEG-ERR` の理由文は接頭辞を持つ（定義）。 |

## 負荷生成ツール

```sh
uv run python -m tools.loadgen --url ws://127.0.0.1:7000 --connections 100 --rate 500 --duration 30
```

モードは 3 つある。

| モード             | 指定             | 内容                                                     |
| ------------------ | ---------------- | -------------------------------------------------------- |
| 受け付けと配信     | 指定なし         | 購読を開き、新しいイベントを投稿して到達までを計測する   |
| 埋める             | `--fill`         | クエリ対象となるイベントを送信して保存させる             |
| 保存済みイベントへのクエリ計測 | `--queries <形>` | `REQ` を送り `EOSE` までを計測する。投稿と同時実行も可能 |

指定が無いときは、イベントを先に生成・署名し、購読を開いてから指定レートで投稿する。
結果は JSON で標準出力に出る。
`--output <ファイル>` でファイルに書き出す。
鍵とタグの値は実行ごとに作り直すため、同じリレーに何度流しても重複しない。
用意する件数が 5,000 以上なら、署名を複数プロセスに分散する。
署名時間は `prepare_s` に出力され、ほかの時間には含まれない。

| オプション         | 既定        | 意味                                                          |
| ------------------ | ----------- | ------------------------------------------------------------- |
| `--url`            | `RELAY_URL` | 相手                                                          |
| `--connections`    | 10          | 購読する接続の数                                              |
| `--subscriptions`  | 1           | 接続 1 本あたりの購読の数                                     |
| `--filter`         | `authors`   | `authors`、`kinds`、`tags`、`ids`、`all`、`mix`               |
| `--publishers`     | 2           | 投稿する接続の数                                              |
| `--rate`           | 100         | 全体で毎秒何件送るか。0 は送れるだけ送る                      |
| `--duration`       | 10          | 送る秒数                                                      |
| `--events`         | 20000       | `--rate 0` と `--fill` のときの件数                           |
| `--authors`        | 100         | 公開鍵の数                                                    |
| `--tags`           | 100         | `t` タグの値の数                                              |
| `--kinds`          | 1           | 使う kind（カンマ区切り）。20000 台を指定すると保存を通らない |
| `--content-bytes`  | 200         | `content` の長さ                                              |
| `--in-flight`      | 100         | 投稿する接続 1 本で、`OK` を待たずに送れる件数                |
| `--drain-timeout`  | 5           | 送り終えたあと、進みが無いまま待つ秒数                        |
| `--sign-processes` | 0           | 署名に使うプロセスの数。0 は CPU の数                         |
| `--compression`    | 無し        | permessage-deflate を申し出る                                 |
| `--processes`      | 1           | 負荷を分けるプロセスの数                                      |
| `--unix-socket`    | 無し        | 接続に使う Unix ドメインソケットのパス                        |
| `--output`         | 標準出力    | 結果を書くファイル                                            |
| `--allow-remote`   | 無し        | ループバックでない相手を許す                                  |
| `--created-at-spread` | 0        | `created_at` を、今から何秒前までの範囲に一様に散らすか       |
| `--created-at-order`  | `random` | `created_at` の割り当て順。`random` は範囲内に無作為に分散し、`ascending` は送信順に古い時刻から新しい時刻へ割り当てる（`--fill` と 1 以上の `--created-at-spread` が必要） |

データ投入とクエリの引数は、下の節にある。

フィルターの型ごとの条件は次のとおり。
どれも `limit: 0` を付け、保存済みのイベントは受け取らない。

- `authors`：公開鍵 1 つ。購読ごとに順に割り当てる。
- `kinds`：kind 1 つ。
- `tags`：`#t` の値 1 つ。
- `ids`：用意したイベントの ID を 10 個。
- `all`：使うすべての kind。どの購読にも全部が届く。
- `mix`：`authors`、`tags`、`kinds` を順に割り当てる。

結果の主な項目は次のとおり。

| 項目                  | 意味                                                             |
| --------------------- | ---------------------------------------------------------------- |
| `processes`           | 実際に使ったプロセスの数                                         |
| `events`              | 用意した件数、送った件数、受け付けられた件数、拒否された理由の内訳 |
| `deliveries`          | 届くはずの件数と、届いた件数。`foreign` はこの実行以外のイベント |
| `per_second`          | 送信、`OK`、配信の毎秒の件数                                     |
| `latency_ms.ok`       | `EVENT` を送ってから `OK` までの時間                             |
| `latency_ms.delivery` | `EVENT` を送ってから購読に届くまでの時間                         |
| `send_lag_ms`         | 予定の時刻から実際に送るまでの遅れ                               |
| `errors`              | 拒否された件数、`OK` が無い件数、届かない配信、重複した配信など    |

時間は、件数、平均、p50、p90、p99、p99.9、最大値を出力する。
`errors.connection` はリレー側から閉じられた接続数である。
`--rate` を指定したときは、遅れても用意した件数を送信する。
ただし `OK` 待ちの空き枠が無いまま `--duration` を過ぎたら打ち切る。

時刻は `time.perf_counter()` で計測する。
Windows でも Linux でも同一ホストのプロセスが共通して参照する単調増加時計なので、送信プロセスと受信プロセスが異なっても差分を取れる。
イベント本体に時刻は入れない。
送信時刻は送信プロセス、到達時刻は受信プロセスが記録し、最後に通し番号で突き合わせる。

`--rate 0` は `--duration` を過ぎると、用意した件数が残っていても送信を終了する。
`send_lag_ms` が大きいときや毎秒件数が伸びないときは、生成側がボトルネックになっている可能性がある。
配信の多い条件（`all` や多数の接続）では、生成側の CPU 使用率も確認する。
配信までの時間には、1 つのプロセスが到達分を順に読む時間が含まれる。
生成側がボトルネックなら、`--processes` を増やして比較する。

### 保存済みイベントへのクエリ計測

先に `--fill` でデータを投入してから `--queries` でクエリを実行する。

```sh
uv run python -m tools.loadgen --url ws://127.0.0.1:7000 --fill --dataset .build/loadtest/dataset.json \
  --events 300000 --authors 5000 --tags 1000 --kinds 1,6 --created-at-spread 2592000 --publishers 8
uv run python -m tools.loadgen --url ws://127.0.0.1:7000 --queries mix --dataset .build/loadtest/dataset.json \
  --query-connections 32 --query-rate 0 --duration 30 --processes 4
```

#### 埋める

`--fill` は `--events` 件を `--publishers` 本の接続で可能な限り高速に送信する。
購読は行わず、`--rate` と `--duration` は使わない。
署名と送信をバッチごとに進めるため、件数が増えても生成側のメモリ消費はほとんど増加しない。
`OK` が `--drain-timeout` 秒進まなければ打ち切る。

完了後、`--dataset` のファイルに同じイベントを再生成するための条件（シードになる実行 ID、公開鍵とタグの値数、kind、`content` の長さ、`created_at` の基準と分散幅と割り当て順、件数）を書き出す。
クエリ実行時はこのファイルから著者、タグ、ID を再生成する。秘密鍵は書き出さない。
同じファイルに 2 回埋めると後の条件で上書きする。
データベースに残っている既存イベントは、時刻範囲のクエリにだけ混入する。

- 使う引数は `--events`、`--authors`、`--tags`、`--kinds`、`--content-bytes`、`--created-at-spread`、`--created-at-order`、`--publishers`、`--in-flight` である。
- `--processes 1` では、署名を `--sign-processes` 個の子プロセスに分ける。
  `--processes` が 2 以上では、各プロセスが自分の分を署名して送り、`--sign-processes` は使わない。
  `--processes` は `--publishers` までに減るので、そろえて増やす。
- 保存しない kind（20000 台）と、置き換えできる kind は、埋めても残らないので使わない。
- 時刻の範囲のクエリを測るなら、`--created-at-spread` を指定する。0 では、全件の `created_at` が同じになる。
- 時刻順のデータベースを作るなら、`--created-at-spread` に 1 以上を指定し、`--created-at-order ascending` を付ける。
  既定の `random` は保存順と時刻順に相関が無いが、`ascending` は実運用に近く、保存順と時刻順がほぼ一致する。
  接続を複数使うため厳密な順にはならない（`--processes` が 2 以上では、プロセス間の進み方の差もずれになる）。
- 結果の `errors.total` が 0 でなければ、件数がそろっていないので、埋め直す。

`--fill` でなくても、`--rate 0 --events N` でイベントは保存されるが、全件をメモリに持ち、条件のファイルを書かない。

#### クエリ

1 回のクエリは、`REQ` を送り、`EOSE` か `CLOSED` を待ち、`EOSE` なら `CLOSE` を送るまでである。
購読 ID は、クエリごとに別にする。

| 引数                  | 既定 | 意味                                                                 |
| --------------------- | ---- | -------------------------------------------------------------------- |
| `--queries`           | 無し | `mix` か、`種類[=割合]` のカンマ区切り（例：`timeline`、`author=3,ids=1`） |
| `--dataset`           | 無し | `--fill` が書いたファイル                                            |
| `--query-connections` | 10   | クエリを送る接続の数                                                 |
| `--query-in-flight`   | 1    | 接続 1 本が同時に開く `REQ` の数                                     |
| `--query-rate`        | 100  | 全体で毎秒の `REQ` の数。0 は送れるだけ送る                          |
| `--duration`          | 10   | クエリを送る秒数                                                 |
| `--query-count`       | 0    | 件数を決めて流すときの `REQ` の数。0 は `--duration` で決める        |
| `--query-sample`      | 100  | 返ったイベントの何件に 1 件を確認するか。1 は全件、0 は確認しない    |
| `--query-seed`        | 0    | フィルターを生成するシード。同じシードと同じ条件ファイルなら n 番目は同じになる |
| `--home-window`       | 14400 | `home` の `since` を、データセットの最新時刻（`--dataset` の `created_at`）から何秒前にするか |

`--query-rate` を指定すると、n 番目のクエリを、開始から n / `--query-rate` 秒後に送る。
`--query-in-flight` の空きが無ければ、遅れて送る。空きを待てないまま `--duration` を過ぎたら打ち切る。
接続 i は、番号を接続の数で割った余りが i のクエリを受け持つので、プロセスの数を変えても、接続ごとのクエリは変わらない。
送り終えたあと、応答が `--drain-timeout` 秒進まなければ、残りを `unanswered` に数えて終える。
`--query-count` を指定したときは、空きを待つのも `--drain-timeout` 秒までである。

フィルターの種類は次のとおり。割合は `mix` の値である。
割合を省いて種類だけを書くと、どれも同じ割合になる。
`home` と `latest` は `mix` に含まれず、`--queries home` や `--queries home=1,author=1` のように指定したときだけ使う。
`mix` の内訳を変えないのは、これまでの計測値と比較できるようにするためである。

| 種類       | 割合 | フィルター                                                                     |
| ---------- | ---- | ------------------------------------------------------------------------------ |
| `author`   | 30   | `authors` 1 個、`limit` 20                                                     |
| `timeline` | 25   | `authors` 100 から 500 個（公開鍵の数が上限）、`kinds` 1 個、`limit` 100       |
| `tag`      | 15   | `#t` の値 1 個、`limit` 100                                                    |
| `ids`      | 15   | `ids` 10 から 100 個。埋めたイベントから最大 20,000 件を選んで、そこから取る   |
| `range`    | 10   | `kinds` 1 個、`since`、`until`（幅は散らした範囲の 100 分の 1）、`limit` 100   |
| `miss`     | 5    | 何にも当たらない。存在しない `authors` 1 個か、存在しない `ids` 10 個          |
| `home`     | なし | `authors` 100 から 500 個（公開鍵の数が上限）、`kinds` はデータセットの全部、`since`、`limit` 20 |
| `latest`   | なし | `authors` 1 個、`limit` 1。応答の小さいクエリの固定コストを計測するために使う |

`home` は、クライアントのフォロー中タイムラインと同じ形のクエリである。
`since` はデータセットの最新時刻の `--home-window` 秒前（0 未満にはしない）で、現在時刻を基準にしない。
`until` は指定しないので、`--with-publish` で投稿した新しいイベントも、条件に合えば結果に含まれる。
`since` で対象を絞るには、`--home-window` より大きい `--created-at-spread` を指定してデータを投入する。

`EVENT` が `limit`（`ids` では個数）を超えないことは、全件で確認する。
フィルターに合うかは、`--query-sample` 件に 1 件を取っておき、計測が終わってから確認する。
取っておくのは、1 つのプロセスにつき 10,000 件までである。

#### 投稿と同時に流す

`--with-publish` を付けると、受け付けと配信の負荷（`--connections`、`--subscriptions`、`--filter`、`--publishers`、`--rate`、`--in-flight`）を、クエリと同時に流す。

```sh
uv run python -m tools.loadgen --url ws://127.0.0.1:7000 --queries mix --dataset .build/loadtest/dataset.json \
  --query-rate 400 --with-publish --rate 500 --connections 50 --kinds 1,6 --duration 30
```

投稿するイベントは、公開鍵とタグの値に条件のファイルのものを使うので、クエリの結果に入っていく。
`--authors` と `--tags` は使わない。`--kinds` と `--content-bytes` は、投稿するイベントに効く。
`EOSE` から `CLOSE` が届くまでの間にクエリの購読へ配信された分は、`live_events` に数える。
投稿したイベントは相手に残るので、繰り返すとデータベースは増える。

`--with-publish` が無いとき、上の受け付けと配信の引数は使わない。

#### 結果

`config`、`processes`、`elapsed_s`、`events`、`deliveries`、`per_second`、`latency_ms`、`send_lag_ms`、`errors` は、受け付けと配信の形と同じである。
`prepare_s` には、署名のほか、公開鍵と ID を作り直す時間も入る。
`--fill` では、署名が送信と並行するので `prepare_s` は 0 で、`errors.unsent` に送れなかった件数が出る。

`queries` の項目は次のとおり。

| 項目                                | 意味                                                        |
| ----------------------------------- | ----------------------------------------------------------- |
| `dataset_events`                    | 条件のファイルの件数                                        |
| `sent`、`eose`、`closed`            | 送った `REQ`、`EOSE` で終わった数、`CLOSED` で終わった数    |
| `unanswered`                        | `EOSE` も `CLOSED` も来なかった数                           |
| `events`、`bytes`                   | `EOSE` か `CLOSED` までに返った `EVENT` の数と、そのメッセージのバイト数（圧縮の前） |
| `live_events`                       | 終わったクエリの購読に届いた `EVENT`                    |
| `checked`、`mismatched`             | フィルターと突き合わせた数と、合わなかった数                |
| `over_limit`                        | `limit` より多く返ったクエリの数                        |
| `per_second`                        | 開始から最後の応答までの、毎秒の `EOSE`、イベント、バイト数 |
| `latency_ms.eose`                   | `REQ` を送ってから `EOSE` まで。`CLOSED` は入らない         |
| `latency_ms.first_event`            | `REQ` を送ってから最初の `EVENT` まで。0 件の結果は入らない |
| `send_lag_ms`                       | 予定の時刻から実際に送るまでの遅れ。`--query-rate 0` では空 |
| `closed_reasons`、`notice_reasons`  | 理由の文ごとの件数                                          |
| `types.<種類>`                      | 種類ごとの `sent`、`eose`、`closed`、`empty`（0 件で終わった数）、`events`、`bytes`、`latency_ms` |

クエリの計測では、`errors` に `query_unanswered`、`query_mismatched`、`query_over_limit` が足される。
クエリの接続が受けた `CLOSED`、`NOTICE`、切断は、`errors.closed`、`errors.notice`、`errors.connection` に入る。

#### 測るときの注意

- リレー本体は既定設定で接続ごとと接続元ごとのレート制限、接続元ごとの量制限（書き込みコストと 1 日の保存量を含む）を持つ。
  超過分は `rate-limited:` や `error:` の理由が付いて返りエラーになる。ベンチマーク時はリレー側で外す。

  ```toml
  [limits]
  max_connections_per_ip = 0
  max_filter_values_per_ip = 0
  max_subscription_memory_percent_per_ip = 0
  event_rate_per_sec = 0
  event_burst = 0
  req_rate_per_sec = 0
  req_burst = 0
  write_cost_per_sec_per_ip = 0
  write_cost_burst_per_ip = 0
  max_stored_mib_per_day_per_ip = 0
  ```

  データベースの残量が 2 割を下回ると、これらを 0 にしても接続元ごとに受け付けを絞る。計測に使う量に対して余裕のある `storage.map_size_mib` を設定する。

- 接続 1 本が同時に持てる購読は、既定で 20 個である。`--query-in-flight` はそれ以下にする。
- 生成側の 1 プロセスが受けられるのは、Windows で優先度を通常以下にした目安で、毎秒 8 万件ほどのイベントか、0 件のクエリで毎秒 8,000 件ほどである。
  `timeline` は、フィルターを作るのに 1 回 0.3 ms ほどかかる。
- `--query-rate 0` の時間には、生成側で順番を待つ時間が入る。
  `--processes` を増やしても毎秒の件数が伸びないことを確認してから、相手の上限とみなす。
- 時間を比較するときは、`--query-rate` を固定して、生成側に余裕のある条件にする。
- Windows では、時計で待つ刻みが 15 ms ほどなので、`send_lag_ms` はその分だけ大きくなる。
- 参照実装リレーはクエリのたびに全件走査するため、ベンチマークには使わない。

### プロセスに分ける

`--processes N` は、接続を N 個の子プロセスに分ける。
1 のときは子プロセスを作らない。

割り振りは次のとおり。

- 購読する接続 i はプロセス i mod N、投稿する接続 j はプロセス j mod N が受け持つ。端数は、番号の小さいプロセスから 1 つずつ多くなる。クエリを送る接続も同じである。
- N が、使う接続の数（購読、投稿、クエリのうち大きいもの）を超えたら、その数まで減らす。
- イベントは親がまとめて 1 回だけ作る。通し番号 n のイベントは、投稿する接続 n mod `--publishers` だけが送る。同じイベントや鍵が、プロセスの間で 2 回使われることは無い。
- `--events` は、この通し番号で分かれる。端数は、番号の小さい投稿する接続から 1 件ずつ多くなる。
- 通し番号 n を送る予定の時刻は、開始から n / `--rate` 秒後である。1 つのプロセスの送信レートは受け持つ投稿する接続の数に比例し、合計は `--rate` になる。

投稿も N 個に分けたいときは、`--publishers` を N 以上にする。
`--in-flight` は、今までどおり投稿する接続 1 本あたりの値である。

進め方は次のとおり。

1. 親がイベントを作り、子を起動する。
2. 全部の子の接続と購読が終わったら、親が共通の開始時刻を配る。
3. 子は投稿し、`OK` を受け終えたら、受け付けられた番号を親に返す。
4. 親が全部の番号を配り直し、子は自分の購読にそれが届くまで待つ。
5. 親が全部の生の値を集め、件数と時間の分布を出す。分位数は、全体の分布から出す。

子が接続や購読に失敗したり、途中で終了したりしたら、親は残りの子を止め、終了コード 1 で終わる。

### Unix ドメインソケット

```sh
uv run python -m tools.loadgen --url ws://localhost/ --unix-socket <パス>
```

`--unix-socket` を指定すると、TCP の代わりにそのソケットへ接続する。
`--url` の `ws://` のホスト名とパスは HTTP リクエストに使う。
同一ホスト上の相手なので、ループバックの確認はしない。
Python が Unix ドメインソケットに接続できない環境（Windows など）では終了コード 2 で拒否する。
参照実装リレーは TCP のみで待ち受ける。
適合性テストにはこのオプションは無い。

## 混合負荷と強制終了の試験

`tools/soak/` は、すべての NIP を有効にしたリレー本体を自分で起動し、メモリの上限、データの整合、処理の継続を確認する。
Linux 専用である（`/proc` からメモリの使用量を読む）。
適合性テストと異なり、接続先は指定できない。

```sh
cargo build -p sabotenic-relay
uv run python -m tools.soak mixed --seconds 60
uv run python -m tools.soak crash --rounds 10
```

| オプション | 既定 | 意味 |
| --- | --- | --- |
| `--binary <ファイル>` | `.build/cargo/debug/sabotenic-relay` | 対象の実行ファイル |
| `--seed <整数>` | 1 | 乱数のシード。操作の選択と内容だけを決める。タイミングは毎回変わる |
| `--keep` | なし | 成功しても作業ディレクトリを残す |
| `mixed --seconds <秒>` | 60 | 負荷をかける時間。起動、後片付け、検査に 10 秒から 30 秒を加えた時間がかかる |
| `mixed --only <種類>` | すべて | 指定した種類のクライアントだけを動かす。繰り返し指定できる。原因の操作を絞るときに使う。種類の名前は `mixed --help` で確認する |
| `mixed --set <表.項目=値>` | なし | リレーの設定を TOML の形式で変更する。繰り返し指定できる（例：`--set search.memory_mib=16`） |
| `crash --rounds <回数>` | 10 | 強制終了の回数。1 回に 5 秒から 10 秒かかる |

`--binary`、`--seed`、`--keep` は `mixed` と `crash` の前に書く。

結果は JSON で標準出力に出力する。
`failures` が空なら終了コードは 0、1 件でもあれば 1、Linux 以外では 2 になる。
設定、データベース、リレーのログは `.build/soak/<種類>-<乱数>/` に置き、失敗したときと `--keep` を付けたときは残す。

設定は `config/relay.example.toml` を読み込み、`[nips]` のすべての項目を true にして作る（`settings.py`）。
NIP を追加したときに試験の設定を変え忘れないようにするためである。ほかの設定が必要な NIP では、`with_every_nip` に値を追加する。

### `mixed`：混合負荷

次のクライアントを同時に動かす。接続元のアドレスは `x-forwarded-for` で分ける。

| クライアント（本数） | 内容 |
| --- | --- |
| 投稿（6） | 通常の投稿、長い日本語、リアクション、置き換え、アドレス指定、削除依頼、期限付き、gift wrap、約 54 KB の一時的なイベント、署名後に内容を変えたイベント |
| 消去依頼（2） | 20 件から 100 件の投稿と gift wrap を保存してから NIP-62 の依頼を送り、消えた投稿を再送する |
| 購読（10） | 値が 400 個から 900 個の `REQ`、`limit` 500、9 個のフィルター。購読を 6 本から 18 本開いたままにする |
| 照合（1） | 保存されているはずの 200 件を ID で読む |
| 検索（2）、件数（2） | 日本語と英語の検索。`hll` の対象になるものとならないものの `COUNT` |
| 同期（4） | 手元に半分だけあるイベントとの同期。応答したまま放置する `NEG-OPEN` |
| 認証（4） | 誤った challenge と正しい `AUTH`、自分宛ての gift wrap、保護されたイベント、アプリのデータ、下書き |
| 管理（1） | 公開鍵、イベント、kind、IP アドレスの禁止と解除、名前の変更。禁止した公開鍵の保存済みの投稿 20 件が、応答の直後に返らないことの確認 |
| 遅い読み取り（14） | 受信バッファを 4 KiB にし、まったく読まないか、0.1 秒ごとに 512 バイトずつ読む |
| 途中の切断（8） | リクエストの途中、メッセージの途中、応答の途中など 11 通りの位置で RST を送る |
| 不正なバイト列（6） | HTTP として読めないバイト列、不正なフレーム |
| 不正なメッセージ（3） | 決まった不正なメッセージと、正しいメッセージを無作為に壊したもの |
| 接続の上限（1） | 1 つの接続元から 60 本を開く |
| 監視（1） | 0.25 秒ごとに 1 件投稿し、ほかの接続への配信と `REQ` の結果を確認する |

試験用の設定では、上限に達する経路も通るように、送信待ちのメモリ（4 MiB）、購読のメモリ（8 MiB）、同期のメモリ（4 MiB）、接続数（128）などを小さくしている。

次のどれかに当てはまると失敗とする。

- 負荷の最中：フィルターに合わないイベント、同じイベントの重複、削除や消去が済んだイベントが返った。保存されているはずのイベントが返らなかった。
  20 秒以内に応答が無かった。監視の接続が切れた。監視の 1 往復が 15 秒を超えた。
- メモリ：`RssAnon` の最大値が「起動直後の値 + 設定の上限から求めた値」を超えた。
  `VmHWM` が、それにデータベースと検索インデックスのファイルの大きさを加えた値を超えた。
  上限の計算（`settings.py` の `memory_limit`）は `crates/relay/README.md` の「メモリ見積もり」と同じ式である。
- 負荷の終了後：全接続を閉じてから 20 秒以内に、`/metrics` の接続数、購読数、書き込みとクエリの待ち、メモリの計上量が 0 に戻らなかった。
  購読のメモリだけは、空のインデックスが使う分としてワーカー 1 つにつき 4 KiB まで認める。
- 停止：SIGTERM から 20 秒以内に終了コード 0 で終わらなかった。ログに `ERROR` か `panicked` がある。
- 停止後のデータベース：`check-database` が不合格になった。`export` の結果に、受け付けたイベントが無い、または削除、消去、置き換え、期限切れで消えたはずのイベントがある。
- 試験が確認していない操作がある（`load.py` の `NEEDED` が 1 回も起きなかった）。

### `crash`：強制終了と再起動

同じデータベースを使って、次の手順を繰り返す。

1. 4 割の確率で、起動してから 0.4 秒以内に SIGKILL で止める（復旧の途中での強制終了）。
2. リレーを起動し、復旧を確認する。
3. 4 本の接続で投稿、置き換え、削除依頼、期限付きイベントを送り、別の接続で管理 API の禁止を繰り返す。
   同時に、タグを 40 個持つ 150 件のイベントを保存し、削除依頼、消去依頼、投稿者の禁止（`banpubkey`）のどれかでまとめて消す。
4. 6 割の確率でその依頼の `OK` か管理 API の応答を受け取った直後（0.1 秒以内）、残りは 0.2 秒から 3 秒後に SIGKILL で止める。
5. 止まった状態で `check-database` と `export` を実行し、結果を記録と比較する。

復旧の確認では、保存済みのイベントが返ること、消えたイベントが返らず、再投稿しても拒否されること、最後に保存した 40 件と無作為に選んだ 40 件が検索で見つかること、
削除と消去の残り（`database-stats` の `events waiting for removal` と、消去中の公開鍵の数）が 0 になること、管理 API の変更がすべて残っていることを確認する。
最後に SIGTERM で止め、終了コードも確認する。

`OK` を受け取る前に強制終了したイベントは、保存されていても保存されていなくても正しい。
記録（`ledger.py`）は、`OK` の true を受け取ったイベントと、それを消す依頼の結果だけを確認の対象にする。
`storage.write_budget` を 64 に下げ、大量の削除が多数のトランザクションに分かれるようにしている。
削除の途中で止まった回が 1 回も無ければ失敗とする。

SIGKILL ではカーネルが書き込み済みのページを失わないため、この試験は停電時の動作（`storage.durability` の効果）を確認できない。
## 不正な入力の試験

`tools/fuzz/` は、リレー本体を 127.0.0.1 で起動し、不正な入力と境界の値を続けて送り、応答と後始末を確認する。
Linux で使う（接続元を 127.0.0.0/8 の別々のアドレスにするため）。リレー本体は先にビルドしておく。

```sh
cargo build -p sabotenic-relay
uv run python -m tools.fuzz --profile everything --seconds 60 --seed 1
```

debug ビルドを使うと、整数オーバーフローと `debug_assert` の違反も検出できる。

| オプション | 既定値 | 意味 |
| --- | --- | --- |
| `--profile` | `everything` | 設定。`default` は既定値、`everything` はすべての NIP と検索ページ、管理 API、アクセスログを有効にしてレート制限を外したもの、`tight` は `everything` の容量と待ち時間の上限を小さくしたもの |
| `--layers` | すべて | 試す層をコンマで区切る。`http`、`frames`、`messages`、`sequences` |
| `--seconds` | 20 | 1 周で新しいケースを始める時間 |
| `--passes` | 1 | 周回数。周回ごとに接続をすべて閉じて計測値とメモリ使用量を確認する |
| `--parallel` | 6 | 層ごとに同時に実行するケースの数 |
| `--seed`、`--first`、`--cases` | 1、0、100 万 | 乱数のシードと、実行するケースの番号の範囲 |
| `--stop-while-busy` | なし | 接続が残っている状態で停止させる |
| `--relay`、`--folder` | `.build/` の下 | リレー本体の実行ファイルと、設定とデータベースを置くディレクトリ。`--folder` の下の `--profile` と同じ名前のディレクトリに前回の試験の結果があれば、削除して作り直す |

| 層 | 送る内容 | 確認すること |
| --- | --- | --- |
| `http` | アップグレード前の要求、NIP-11、検索ページ、アイコン、管理 API、計測値への要求を変形したもの | 応答の形式と長さ、想定した状態コード、時間内の切断 |
| `frames` | 断片化したメッセージ、割り込む制御フレーム、RFC 6455 に反するフレーム | `ping` への応答、閉じるときのコード、時間内の切断 |
| `messages` | 正しいメッセージと、その JSON の構造か文字列を変形したもの。内容が境界の値の、正しく署名したイベント | メッセージごとに応答があること、`EVENT` 1 件に `OK` が 1 つ、保存したイベントが同じ内容で返ること、返したイベントがフィルターに合い、重複しないこと。フィルターが 1 つなら新しい順に並ぶこと。あらかじめ取り込んだイベントへの `REQ` と `COUNT` は、結果が Python で求めたものと一致すること |
| `sequences` | 応答を待たない操作の列（同じ ID の購読の置き換え、認証、同期、大きい応答の途中の要求と切断、遅い受信） | 最後の購読が正しく終わること、`EVENT` と `COUNT` の応答が揃うこと、終えた後に何も届かないこと |

どの層でも、`OK`、`CLOSED`、`NOTICE`、`NEG-ERR` の理由の形式と、理由に内部の情報（ファイルのパスなど）が含まれないことを確認する。
試験の間は、別の接続が投稿と購読を続け、時間内に応答が届くことを確認する。
結果の `slowest_sync_ms` は、同じディレクトリの別のファイルへの `fsync` に要した最長の時間である。
これが数秒に及ぶときは、投稿への応答の遅れはディスクの待ち時間による可能性が高い。
試験の後は、接続数、購読数、メモリなどの計測値が 0 に戻ること、停止の終了コードが 0 であること、`check-database` が成功することを確認する。
購読インデックスの計測値だけは、空でもワーカーごとに構造体の大きさ（2 KiB 未満）が残るため、その分を許容する。

ケースごとに、シード、層、番号から乱数を作る。
欠陥の候補が見つかると、層と番号を表示して終了コード 1 で終わる。次のように 1 件だけを再実行できる。

```sh
uv run python -m tools.fuzz --profile everything --layers messages --seed 1 --first 123 --cases 1
```

時刻、ほかの接続の動作、リレーの状態は毎回異なるため、1 件だけでは再現しないことがある。
そのときは同じシードで全体を実行する。

## ツール自身のテスト

- `test_schnorr.py` の値は bitcoin/bips の `bip-0340/test-vectors.csv` で、番号も同じ。署名の向きは秘密鍵が 3 の 0 番だけを検証する。
- `test_event.py` の ID は `printf '%s' '<シリアライズ>' | sha256sum` で確認できる。
- `test_client.py` は、`OK` と `CLOSED` に追加要素を付けて返すモックリレーでクライアントが読めることを検証する。challenge の保持と `NEG-ERR` の扱いも、決まったメッセージを送るモックリレーで検証する。
- `test_negentropy.py` は、`Varint`、フィンガープリント、メッセージの形式を本文から手で組み立てた値と比較する。クライアント側とサーバー側を直接つなぎ、固定シードで生成した集合の差分が求まることを、メッセージの大きさの上限を変えて検証する。
- `test_hll.py` は、NIP-45 の本文の例と、固定シードで生成した公開鍵を使う。推定値は標準誤差（約 6.5%）の 3 倍まで許す。
- `test_nip43.py` は、本文の例と同じ形のタグと、固定の名前から作った鍵を使う。別の鍵で署名した一覧や、`-` タグの無い一覧を拒否することも検証する。
- `test_http_auth.py` は、NIP-98 の本文の例と、NIP-98 のヘッダーを検証する小さな HTTP サーバーを使う。
- `test_refrelay.py` は、起動オプションを変えた参照実装リレーを対象に、認証、消去の依頼、同期を検証する。
- `test_search_page.py` は、リレー本体の検索ページ（`crates/relay/assets/search.html`）から DOM を使用しない関数を取り出し、`node` で実行して検証する。
  Bech32 の値は NIP-19 と NIP-21 の本文の例である。タイムゾーンは `Asia/Tokyo` に固定する。`node` が無い環境ではスキップする。
  画面の動作は対象外のため、変更したときはブラウザーで確認する。
- `test_fuzz.py` は、`tools/fuzz/` の入力の生成と、応答の判定を検証する。リレー本体は起動しない。
- `test_store.py` は、ID と署名を持たないモックイベントで参照実装リレーのルールだけを検証する。
- `test_loadgen.py` は参照実装リレーを起動し、小規模負荷を単一プロセスと複数プロセスで実際に流す。割り振りと結果集計も検証する。Unix ドメインソケットを実際に使うテストは利用可能な環境でのみ動作する。
- `test_soak.py` は、混合負荷と強制終了の試験のうち、設定の生成、メモリの上限の計算、保存されているはずのイベントの記録、ログと計測値の読み取りを検証する。リレーは起動しない。
- `test_loadgen_queries.py` は、埋めるモードとクエリモードを、参照実装リレーと固定応答を返すモックリレーを対象に検証する。フィルター生成、割合、サンプリング確認も検証する。

## リレー本体を検証する

1. リレー本体を 127.0.0.1 で起動する。起動方法はリレー本体の文書に従う。
2. 適合性テストを実行する。`uv run pytest tools/conformance --relay-url ws://127.0.0.1:<ポート>`
3. 本文に基づく分を先に通す場合は `-m "not unspecified"` を付ける。
4. 通ったら負荷をかける。`uv run python -m tools.loadgen --url ws://127.0.0.1:<ポート>`
5. 保存、メモリ、接続の処理を変更したときは、混合負荷と強制終了の試験を実行する（「混合負荷と強制終了の試験」）。

リレー本体と結果を突き合わせるときは、参照実装リレーにも同じイベントとフィルターを送り、返る ID の集合と順序を比較する。
`tools/nostr/client.py` の `RelayClient` が使える。
