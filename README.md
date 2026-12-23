# sabotenic-relay

A Nostr relay written from scratch in Rust, built to get the most out of a single small VPS.
The documentation is in Japanese. Log and error messages are in English.

Rust で一から開発した Nostr リレー。
小型の VPS 1 台（数コア、メモリ数 GB、SSD）の性能を使い切ることを目標としている。

開発中のため、設定項目と保存形式は予告なく変更される。

## 主な機能

- 対応する NIP は 01 と 11 を除いて、設定で 1 つずつ有効・無効を切り替えられる（「対応する NIP」の節）。
- イベントは LMDB に保存する。WebSocket、購読インデックス、全文検索インデックス（文字 n-gram）はこのリポジトリ内で実装している。
- 受け付けるイベントを条件で絞り込める（kind、本文長、base64 の data URL、作成時刻、Proof of Work、頻度、接続元ごとの保存量）。
- 接続元の国でアクセスを制限できる（リバースプロキシが付与する国ヘッダーおよび MMDB 形式のデータベース）。
- 管理 API（NIP-86）を有効にすると、公開鍵、イベント、kind、IP アドレスの禁止と許可や、リレーの名前の変更を、再起動せずに行える。
- メンバー管理（NIP-43）を有効にすると、招待コードによる参加と離脱を受け付け、メンバー一覧をリレーの鍵で署名して公開する。
- グループ（NIP-29）を有効にすると、グループの作成、参加、投稿の可否をリレーが判定し、非公開のグループの投稿をメンバーだけに返す。
- `web.search_page` を有効にすると、ブラウザーで開いたときに最新投稿の一覧と検索ページを返す。検索には `nips.nip50` も必要である。
- 稼働状況の数値を定期的にログへ出力する。設定すると、Prometheus 形式の出力（`[metrics]`）と、接続と投稿を記録するアクセスログ（`[access_log]`）も使える。
- 保存済みのイベントを JSONL で書き出し、別のデータベースに取り込める（`export`、`import`）。

## 試し方

Rust（最小サポートバージョンは `Cargo.toml` の `rust-version`）と C コンパイラが必要である。

```sh
cargo run --release -p sabotenic-relay
```

設定ファイルが無くても既定値で起動する。`ws://127.0.0.1:7777` で待ち受け、`data/db` に保存する。
別の端末で次のコマンドを実行すると、リレーの情報（NIP-11）が JSON で返る。`supported_nips` に、有効な NIP の番号が並ぶ。

```sh
curl -H 'Accept: application/nostr+json' http://127.0.0.1:7777/
```

終了するには Ctrl-C を押す。

### 設定を変える

設定サンプルをコピーし、変更する項目を書き換える。サンプルの値は既定値と同じである。
省略した項目には既定値が適用されるため、変更する項目だけを書いたファイルでもよい。例えば、全文検索と検索ページを有効にし、`COUNT` を無効にするには次のように書く。

```toml
[nips]
nip45 = false
nip50 = true

[web]
search_page = true
```

`--check-config` を付けると、起動せずに設定を検証し、有効な NIP の番号と警告を表示する。

```sh
cp config/relay.example.toml config/relay.local.toml
cargo run --release -p sabotenic-relay -- --config config/relay.local.toml --check-config
cargo run --release -p sabotenic-relay -- --config config/relay.local.toml
```

### 公開する

リレーは TLS を終端しない。TLS を終端するリバースプロキシやトンネルの背後に配置する。
その場合は `server.client_ip_header` と `server.trusted_proxies` を設定する。空のままにすると、全員が 1 つの接続元として数えられ、接続元ごとの上限がリレー全体の上限になる。

全項目の説明は `config/relay.example.toml` に、起動オプションと動作仕様は `crates/relay/README.md` に記載している。

## 対応する NIP

| NIP | 機能 | 既定 | 切り替えるキー | 有効にするときに必要な設定 |
| --- | --- | --- | --- | --- |
| 01 | 基本プロトコル | 常に有効 | | |
| 04 | 暗号化ダイレクトメッセージの閲覧を署名者と宛先に制限 | 無効 | `nips.nip04` | `nips.nip42` |
| 09 | 削除依頼 | 有効 | `nips.nip09` | |
| 11 | リレーの情報 | 常に有効 | | |
| 13 | Proof of Work の要求 | 無効 | `nips.nip13` | `limits.min_pow_difficulty` |
| 17、59 | gift wrap（ダイレクトメッセージなど）の閲覧を署名者と宛先に制限 | 無効 | `nips.nip59` | `nips.nip42` |
| 29 | リレーが管理するグループ（メンバー、権限、閲覧の制限、サブグループ） | 無効 | `nips.nip29` | `nips.nip42`、`server.public_url`、`server.secret_key_file`、グループを作成できる人（`management.admins` または `groups.creators`） |
| 37 | 下書きの閲覧を署名者に制限 | 無効 | `nips.nip37` | `nips.nip42` |
| 40 | イベントの期限 | 有効 | `nips.nip40` | |
| 42 | クライアントの認証 | 無効 | `nips.nip42` | `server.public_url` |
| 43 | メンバー管理（招待コード、メンバー一覧、ロール） | 無効 | `nips.nip43` | `nips.nip42`、`nips.nip70`、`server.secret_key_file`、`management.state_file` |
| 45 | 件数の問い合わせ（`COUNT`、HyperLogLog） | 有効 | `nips.nip45` | |
| 50 | 全文検索 | 無効 | `nips.nip50` | |
| 62 | 消去依頼 | 無効 | `nips.nip62` | `server.public_url` |
| 67 | `EOSE` のヒント | 有効 | `nips.nip67` | |
| 70 | 保護されたイベント。`nips.nip42` も有効なら、本人からの投稿だけを受け付ける | 有効 | `nips.nip70` | |
| 77 | 差分の同期（Negentropy） | 無効 | `nips.nip77` | |
| 78 | アプリのデータの閲覧を署名者に制限 | 無効 | `nips.nip78` | `nips.nip42` |
| 86、98 | 管理 API と、その認証 | 無効 | `nips.nip86` | `server.public_url`、`management.admins`、`management.state_file` |

無効にしたときの動作は `crates/relay/README.md` の「NIP ごとの有効・無効」に、対応しない NIP とその理由は `docs/architecture.md` の「対応しない NIP」に記載している。

## ドキュメント

| 場所                       | 内容                                                                 |
| -------------------------- | -------------------------------------------------------------------- |
| `docs/architecture.md`     | 設計の正本。リソース設計、処理フロー、保存形式、対応 NIP             |
| `docs/setup.md`            | 開発環境の構築手順                                                   |
| `docs/tools.md`            | 開発用ツール（参照実装リレー、適合性テスト、負荷生成ツール）         |
| `docs/benchmarks.md`       | ベンチマーク記録                                                     |
| `docs/interop.md`          | 仕様本文と実装の実際の挙動が食い違う点                               |
| `crates/<名前>/README.md`  | クレートごとの使い方と設計判断                                       |
| `AGENTS.md`、`HANDOFF.md`  | 開発ルールと現在の状況                                               |

## 開発

```sh
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --all --check
uv run pytest
```

コードとスクリプトにはコメントを書かない、実行時の出力文字列は英語で書く、といった規約がある（`AGENTS.md` の「ルール」）。
いずれもテストで自動検出する。

## ライセンス

MIT（`LICENSE`）。
