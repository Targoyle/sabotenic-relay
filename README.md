# sabotenic-relay

A Nostr relay written from scratch in Rust, built to get the most out of a single small VPS.
The documentation is in Japanese. Log and error messages are in English.

Rust で一から書いた、Nostr のリレー。
小型の VPS 1 台（数コア、メモリ数 GB、SSD）の性能を使い切ることを目標にしている。

開発中で、設定の項目と保存の形式は、予告なく変わる。

## できること

- NIP-01、09、11、40、45、70 に答える。設定で、Proof of Work の要求（NIP-13）と全文検索（NIP-50）が加わる。
- イベントは LMDB に保存する。WebSocket、購読の索引、全文検索の索引（文字の n-gram）は、このリポジトリの中で実装している。
- 利用者を国で限れる（前段が付ける国のヘッダーと、MMDB 形式のデータベース）。
- 受け取るイベントを絞れる（kind、本文の長さ、base64 の data URL、作成の時刻、Proof of Work、頻度）。
- ブラウザーで開くと、新しい投稿の一覧と検索のページを返す。
- TLS は終端しない。TLS を終端するプロキシやトンネルの後ろに置く。

## 動かす

Rust（下限は `Cargo.toml` の `rust-version`）と、C のコンパイラが要る。

```sh
cargo run --release -p sabotenic-relay -- --config config/relay.example.toml
```

設定の項目と既定値は `config/relay.example.toml` に、起動のオプションと動きの決まりは `crates/relay/README.md` にある。

## 文書

| 場所                       | 中身                                                       |
| -------------------------- | ---------------------------------------------------------- |
| `docs/architecture.md`     | 設計の正本。資源の見立て、処理の流れ、保存の形、対応する NIP |
| `docs/setup.md`            | 開発の環境の作り方                                         |
| `docs/tools.md`            | 開発用のツール（参照用のリレー、適合性の検査、負荷の生成） |
| `docs/benchmarks.md`       | 計測の記録                                                 |
| `docs/interop.md`          | 仕様の本文と、実際の動きが食い違う点                       |
| `crates/<名前>/README.md`  | クレートごとの使い方と、設計の判断                         |
| `AGENTS.md`、`HANDOFF.md`  | 開発の決まりと、今の状態                                   |

## 開発

```sh
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --all --check
uv run pytest
```

コードとスクリプトにはコメントを書かない、実行時に出す文字は英語で書く、などの決まりがある（`AGENTS.md` の「ルール」）。
どちらも、テストが確認する。

## ライセンス

MIT（`LICENSE`）。
