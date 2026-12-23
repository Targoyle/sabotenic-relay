# ほかの実装との違い

仕様の本文と、広く使われている実装の動きが食い違う点を、ここに記録する。
リレーの動きをどちらに合わせたかは、`docs/architecture.md` に書く。

実装は変わるので、調べた日を添える。判断を見直すときは、ソースを取り直して確認する。

## ID の計算での制御文字（2026-12-22 に調査）

NIP-01 の本文は、ID の計算に使う直列化で、決まった 7 文字だけをエスケープし、ほかの文字はそのまま入れると定める。
JSON の標準の書き出しは、残りの制御文字（U+0000 から U+001F）を `\u00xx` と書く。
標準の書き出しをそのまま使う実装は、本文と違う ID を計算する。

| 実装                         | 直列化                   | U+0001 など              | U+007F        |
| ---------------------------- | ------------------------ | ------------------------ | ------------- |
| nostr-tools                  | `JSON.stringify`         | `\u0001`                 | そのまま      |
| rust-nostr                   | `serde_json`             | `\u0001`                 | そのまま      |
| strfry                       | `tao::json::to_string`   | `\u0001`                 | `\u007f`      |
| go-nostr                     | 自前（`escapeString`）   | `\u0001`                 | そのまま      |
| khatru（go-nostr に依存）    | go-nostr と同じ          | `\u0001`                 | そのまま      |
| nostr-rs-relay               | `serde_json`             | `\u0001`                 | そのまま      |
| nostream                     | `JSON.stringify`         | `\u0001`                 | そのまま      |
| Quartz（Amethyst）           | 自前                     | `\u0001`                 | そのまま      |
| nostrdb（Damus）             | 自前                     | そのまま                 | そのまま      |
| go-nostr の後継のライブラリ  | 自前                     | そのまま（後退と改ページも） | そのまま   |

分かったこと：

- 多数は `\u00xx`（16 進数は小文字）の形で計算する。本文どおりの形で計算する実装は少ない。
- strfry は U+007F も `\u007f` として計算する。本文にも、ほかの実装にも合わない。
  U+007F をそのまま入れて計算したイベントが、strfry で動くリレーに断られたという報告がある。
- U+2028、U+2029、`/`、`<`、`>`、`&`、ASCII でない文字は、上の実装ではどれもそのまま入る。
  Go の `encoding/json` をそのまま使うと `<`、`>`、`&` がエスケープされ、ID が合わなくなる（別の実装での報告がある）。
- U+0001 などの制御文字を含むイベントが、実際にリレーに断られたという報告は見つからなかった。
  こうしたイベントがどれくらい流れているかも分かっていない。

本文の規則が入った経緯：

- 規則は、NIP のリポジトリの PR #635 で入った（2023 年）。標準の JSON と違う点は、その PR でも、issue #354 と #1403 でも指摘されている。どちらの issue も解決していない。

確認の度合い：

- 各実装のソースは、公開のリポジトリから該当の箇所を取り出して確認した。ファイルの全体を読んだわけではない。
- strfry は、依存するライブラリのエスケープの条件（32 未満と 127）から判断した。strfry が固定しているバージョンまではたどっていない。
- go-nostr の後継のライブラリは、第三者が写したコードで確認した。本家の現在のコードは見ていない。
- khatru は依存を確認しただけで、そのバージョンの go-nostr のコードは見ていない。

出典：

- nostr-tools：<https://github.com/nbd-wtf/nostr-tools>（`pure.ts` の `serializeEvent`、`getEventHash`）
- rust-nostr：<https://github.com/nostrdevkit/nostr>（`nostr/src/event/id.rs`）
- strfry：<https://github.com/hoytech/strfry>（`src/events.cpp` の `nostrHash`）、<https://github.com/taocpp/json>（`internal/escape.hpp`）
- go-nostr：<https://github.com/nbd-wtf/go-nostr>（`helpers.go` の `escapeString`、`event.go`）
- nostr-rs-relay：<https://github.com/scsibug/nostr-rs-relay>（`src/event.rs` の `to_canonical`）
- nostream：<https://github.com/cameri/nostream>（`src/utils/event.ts`）
- nostrdb：<https://github.com/damus-io/nostrdb>（`src/nostrdb.c`）
- Quartz：<https://github.com/vitorpamplona/quartz>
- NIP-01 の規則の経緯：<https://github.com/nostr-protocol/nips/pull/635>、<https://github.com/nostr-protocol/nips/issues/354>、<https://github.com/nostr-protocol/nips/issues/1403>

## 検索のフィルターと、新しく届くイベント（NIP-50）

NIP-50 の本文は、`search` を持つフィルターの購読を、`EOSE` のあとどう扱うかを決めていない。
このリレーは、次のようにする。

- `search` を持つフィルターは、保存済みのイベントだけを返す。
  `EOSE` のあとに届いたイベントは、一致しても配信しない。
- 1 つの `REQ` に、`search` のあるフィルターと無いフィルターが混ざっていれば、無いほうに一致したイベントは今までどおり配信する。
- `EOSE` のあとも、購読は `CLOSED` で閉じない。`CLOSE` が届くまで、購読の数に数える。

配信しないのは、届いたイベントの 1 件ずつを、すべての検索語と照合する手間がかかるためである。
検索の結果を画面に出し続けたいクライアントは、同じ検索をもう一度送る。

ほかに、本文と違うか、本文が決めていない点：

- 結果は一致の良さの順ではなく、保存の新しい順に返す（本文は良さの順を SHOULD としている）。
- `COUNT` と `search` の組み合わせは `CLOSED` で断る（本文は触れていない）。

ほかの実装がどう扱うかは、調べていない。

## 保護されたイベント（NIP-70）

NIP-70 は、`["-"]` を含むイベントを断ることを、リレーの既定の動作と定める（MUST）。
受け取るリレーは、先に NIP-42 の認証を求め、認証した公開鍵がイベントの公開鍵と同じときだけ受け取る。
このリレーには認証が無いので、常に断る。理由文は `blocked:` で始める。認証しても受け取れないので、`auth-required:` は使わない。

本文と違うか、していない点：

- **印の判定を、本文より広く取る。** 本文の印は、要素が 1 つの `["-"]` である。
  このリレーは、最初の要素が `-` のタグなら、後ろに要素が続いていても（`["-", "x"]` など）保護されているとみなす。
  印のつもりで書かれたイベントを広めてしまうより、断るほうが害が小さいためである。
- **保護されたイベントを埋め込んだリポストは、断っていない。** 本文は、断るべき（SHOULD）としている。
  リポストの `content` の中は見ずに、ふつうのイベントとして受け取る。
- 断るようになる前に保存したイベントは消さない。問い合わせには、今までどおり返す。
  同じものがもう一度届いたら、重複ではなく `blocked:` で断る。

ほかの実装がどう扱うかは、調べていない。

## 同じ URL が返す 3 通りの答え（2026-12-23 に調査）

NIP-11 は、リレーの情報を、WebSocket と同じ URI で返すと定める。
検索のページを有効にすると（`web.search_page`）、このリレーは、同じ `GET /` に、ヘッダーによって 3 通りの答えを返す。

| 要求                                | 答え                         |
| ----------------------------------- | ---------------------------- |
| `Upgrade: websocket`                | 101、WebSocket               |
| `Accept: application/nostr+json`    | 200、NIP-11 の文書（JSON）   |
| `Accept` に `text/html` がある      | 200、検索のページ（HTML）    |

どれでもない要求には、426 を返す。ページが無効なら、3 つ目も 426 になる。

気を付けること：

- `Accept` を付けずに NIP-11 の文書を取ろうとするクライアントには、ページの有無によらず、JSON を返さない。
- 応答には `Vary: Accept, Upgrade` を付けるが、`Vary` を見ないキャッシュもある。前段で `/` をキャッシュする設定にはしない。
- ブラウザーのスクリプトがページと同じ URL から NIP-11 の文書を取ると、ブラウザーのキャッシュで、ページと入れ替わることがある。
  このリレーのページは、`cache: "no-store"` を付けて取る。

### CSP の `'self'` と WebSocket

CSP Level 3 は、`'self'` が、同じホストとポートの `ws:` と `wss:` にも当たると定める（`http:` のページでは両方、`https:` のページでは `wss:`）。
すべてのブラウザーがそうなっているわけではない。

- WebKit（Safari）は、`connect-src 'self'` で、同じホストの `wss:` を止めていた。Safari 15.3 でも止まるという報告がある。
  修正は 2022 年 4 月に WebKit に入った。どのバージョンの Safari から入っているかは、確認できていない。
- MDN も、`'self'` が WebSocket に当たらないブラウザーがあると注意している。

このリレーは、`'self'` に加えて、`Host` から作った `ws://` と `wss://` を書く（`docs/architecture.md` の「検索のページ」）。

出典：

- CSP Level 3：<https://www.w3.org/TR/CSP3/>（「Does url match expression in origin with redirect count?」）
- WebKit：<https://bugs.webkit.org/show_bug.cgi?id=201591>、<https://bugs.webkit.org/show_bug.cgi?id=235873>
- MDN：<https://developer.mozilla.org/en-US/docs/Web/HTTP/Reference/Headers/Content-Security-Policy/connect-src>

### 前段が HTML に手を加える場合（2026-12-23 に確認）

リレーの前に置いた代理が、通る HTML に手を加えることがある。
実際に、利用状況を計測するスクリプトを読み込むタグが、検索のページの末尾に差し込まれた（本文が 23,056 バイトから 23,423 バイトに増えた）。
NIP-11 の文書（JSON）と WebSocket には、手が加わらなかった。

- ページは壊れない。差し込まれたのは外のスクリプトを読み込むタグで、ページ自身のスクリプトとスタイルは変わらない。CSP のハッシュは合ったままである。
- 差し込まれたスクリプトは動かない。CSP が、ハッシュの合わないスクリプトの読み込みを止める。ブラウザーで、読み込みが 0 バイトで終わることを確認した。
  開発者ツールのコンソールには、止めたという報告が出る。
- 差し込みをやめさせるには、前段の設定で、このホスト名を計測の対象から外す。
  外したあと、届く本文が、リレーの持つファイルと 1 バイトも違わないことを確認した（23,056 バイト）。圧縮は続いていて、転送は約 8 KB のままである。
- リレーの側から求める方法は、`Cache-Control` の `no-transform`（中継する側に、本文を変えないよう求める指示）である。今は付けていない。
  - 使った前段の文書では、`public, no-transform` のときに差し込まないとされている。ページのキャッシュは `private` にしているので、その組み合わせで効くかは確認していない。
  - 同じ文書では、`no-transform` があると圧縮もしない。ページは、圧縮されると約 8 KB で届く（圧縮なしでは 23 KB）。
  - 害は CSP で止まっているので、圧縮を優先した。
- 前段が、ページ自身のスクリプトを書き換える機能（読み込みを遅らせるものなど）を持つことがある。
  有効にすると、ハッシュが合わなくなり、ページのスクリプトが動かなくなる。このホスト名では使わない。
