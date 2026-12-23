# sabotenic-relay

A Nostr relay written from scratch in Rust, built to get the most out of a single small VPS.
The documentation is in Japanese. Log and error messages are in English.

Rust で一から開発した Nostr リレー。
小型の VPS 1 台（数コア、メモリ数 GB、SSD）の性能を使い切ることを目標としている。

開発中のため、設定項目と保存形式は予告なく変更される。

## 主な機能

- NIP-01、09、11、40、45、67、70 に対応する。設定により Proof of Work の要求（NIP-13）、クライアントの認証（NIP-42）、メンバー管理（NIP-43）、全文検索（NIP-50）、消去依頼（NIP-62）、非公開のイベントの閲覧の制限（NIP-04、17、37、59、78）、管理 API（NIP-86、NIP-98）も有効にできる。01 と 11 以外は、NIP ごとに有効・無効を切り替えられる。
- イベントは LMDB に保存する。WebSocket、購読インデックス、全文検索インデックス（文字 n-gram）はこのリポジトリ内で実装している。
- 接続元の国でアクセスを制限できる（リバースプロキシが付与する国ヘッダーおよび MMDB 形式のデータベース）。
- 受け付けるイベントを条件で絞り込める（kind、本文長、base64 の data URL、作成時刻、Proof of Work、頻度）。
- メンバー管理を有効にすると、招待コードによる参加と離脱を受け付け、メンバー一覧をリレーの鍵で署名して公開する。
- 管理 API を有効にすると、公開鍵、イベント、kind、IP アドレスの禁止と許可や、リレーの名前の変更を、再起動せずに行える。
- ブラウザーでアクセスすると、最新投稿の一覧と検索ページを返す。
- TLS は終端しない。TLS を終端するリバースプロキシやトンネルの背後に配置する。

## 起動方法

Rust（最小サポートバージョンは `Cargo.toml` の `rust-version`）と C コンパイラが必要である。

```sh
cargo run --release -p sabotenic-relay -- --config config/relay.example.toml
```

設定項目と既定値は `config/relay.example.toml` に、起動オプションと動作仕様は `crates/relay/README.md` に記載している。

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
