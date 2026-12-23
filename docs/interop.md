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
