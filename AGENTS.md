# AGENTS.md

このファイルが正本である。`CLAUDE.md` はこれを読み込むだけのポインタ。
毎セッション全体が読まれるため 200 行以内に保ち、詳細は「リポジトリ構成」の先にある文書へ記載する。

特定の PC、サーバー、人だけに当てはまる指示と記録は、ファイル名に `.local.` を含むファイルへ分離している。
git 管理外のため存在しなければスキップする。存在する場合は作業前に必ず次のファイルを読む。

@AGENTS.local.md

## プロジェクト概要

sabotenic-relay は、Nostr リレーを Rust で一から実装するプロジェクトである。
小型の VPS 1 台（数コア、メモリ数 GB、SSD）の性能を使い切ることを目標とし、必要であれば OS イメージまで専用に構築する。

リレー本体（フェーズ 2）は完成し、計測と最適化（フェーズ 3）を続けている。フェーズ 5 の機能（認証、同期、管理 API、全文検索、グループ）は先に実装し、`[nips]` の設定で有効・無効を切り替える。
フェーズの定義は `docs/architecture.md` の「開発フェーズ」、進捗と次の作業は `HANDOFF.md` に記載している。

## 環境

- 生成物、キャッシュ、ツールはプロジェクトディレクトリ内に配置する。
  - cargo のビルド生成物は `.build/cargo/`、CLI は `.tools/`（`cargo install --root .tools`）、uv は `.venv/` と `.uv-cache/`、実行時データは `data/`。
- 使用するのは Rust stable（edition 2024、最小サポートバージョン（MSRV）は `Cargo.toml` の `rust-version`）と uv（Python 3.14）。
- 本番の対象は Linux x86_64。フェーズ 2 までは開発とテストを Windows と Linux の両方で通す。
  Linux 固有の機能（io_uring など）は `cfg` で分離する。
- Python は開発用ツール（適合性テスト、負荷生成ツール、集計）に限定する。リレー本体のビルドや実行を Python に依存させない。
- 導入手順とプロジェクト外に残るキャッシュ一覧は `docs/setup.md` を参照する。

## よく使うコマンド

| 目的                  | コマンド                                                                               |
| --------------------- | -------------------------------------------------------------------------------------- |
| Rust のテスト         | `cargo test --workspace`                                                               |
| Rust の lint と整形   | `cargo clippy --workspace --all-targets -- -D warnings`、`cargo fmt --all --check`     |
| ベンチマーク          | `cargo bench -p <クレート>`                                                            |
| Python のテスト、lint | `uv run pytest`、`uv run ruff check tools`                                             |

## ルール

- [MUST] このリポジトリは公開している。以下の情報はファイルにも commit メッセージにも書かない。
  - サーバーを特定できる情報（事業者、プラン、ホスト名、IP アドレス、契約番号）
  - 攻撃の手がかりになる運用情報（ログイン経路、ユーザー名、ファイアウォール設定、OS やカーネルのバージョン、本番設定値、監視エンドポイント、バックアップ保存先）
  - 特定の PC や人に関する情報
  記載が必要なものは、ファイル名に `.local.` を含むファイル（git 管理外）に置く。
  commit 前に `.githooks/` の検査が走るよう設定しておく（`docs/setup.md`）。
- [MUST] 秘密鍵（`nsec1...` や 16 進数の秘密鍵）、証明書の鍵、トークンをファイルに書かない。
  テスト用の鍵は、公開されているテストベクターか、テスト内で固定シードから生成した値だけを使用する。
- [MUST] 既定値はコードと `config/*.example.toml` に置く。本番の値は `*.local.*` に置く。
- [MUST] 外部から来るバイト列を信用しない。サイズ上限を決めてから読み込み、解析の失敗は `Result` で返す。
  外部入力で panic する経路を作らない（添え字アクセス、`unwrap`、整数オーバーフロー、無制限のメモリ確保）。
- [MUST] `sabotenic-proto`、`sabotenic-ws`、`sabotenic-subs`、`sabotenic-geoip`、`sabotenic-search`、`sabotenic-negentropy` には入出力もランタイムも入れない（`docs/architecture.md` の「クレート構成と責務」）。
- [MUST] 設計を変更するときは `docs/architecture.md` を同じ commit で更新する。
- [MUST] コードとスクリプトにコメントを書かない。行コメント、ブロックコメント、文書コメント（`///`、`//!`）、Python の docstring、lint 抑制用のディレクティブコメントも含む。
  リレーが返すページ（HTML、CSS、JavaScript）も同様とする。
  説明は識別子名、型、テスト名で表現し、補足が必要な内容はクレートの `README.md` か `docs/` に記載する。
  設定ファイルとマニフェスト（TOML、`.gitignore` など）のコメントは対象外とする。残存コメントは `cargo test` と `uv run pytest` が検出する。
- [MUST] リレーとライブラリが出力する実行時の文字列（ログ、エラーメッセージ、コマンド出力、クライアントへの応答文言）は英語で書く。
  ドキュメント、テスト名、設定サンプルのコメント、利用者向けページは日本語を維持する。
  テスト以外の Rust コードに非 ASCII 文字を含む文字列が残ると、`cargo test` が検出する（`crates/devcheck/README.md`）。
- [MUST] `unsafe` を書くときは、安全性が成り立つ前提条件を該当クレートの `README.md` の「unsafe の前提」に箇所と組で記載する。使用しないクレートには `#![forbid(unsafe_code)]` を付ける。
- [SHOULD] 高速化はベンチマークと組で導入し、変更前後の数値を `docs/benchmarks.md` に記録する。
- [SHOULD] 解析やエンコードには、仕様の例示テストに加えてプロパティベーステスト（proptest）を書く。
- [MUST] ライセンスは MIT（`LICENSE`）。依存関係を追加する前に、MIT ライセンスのソフトウェアに組み込んで配布可能か確認する。
  コピーレフトライセンス（GPL、AGPL、LGPL など）は追加しない。
- [SHOULD] 依存関係を追加する前に保守状況を確認し、追加理由を commit メッセージに書く。
- commit メッセージは絵文字 1 文字と日本語の短文にする（例：`🔧 購読インデックスを追加`）。

## リポジトリ構成

| 場所               | 内容                                                                                  |
| ------------------ | ------------------------------------------------------------------------------------- |
| `crates/proto/`    | Nostr プロトコル（`sabotenic-proto`）。イベント、フィルター、メッセージ               |
| `crates/ws/`       | WebSocket（`sabotenic-ws`）。HTTP アップグレードとフレーム処理                        |
| `crates/store/`    | 保存とクエリ（`sabotenic-store`）。LMDB                                               |
| `crates/subs/`     | 購読インデックス（`sabotenic-subs`）。受信イベントに一致する購読を検索する            |
| `crates/geoip/`    | 国判定（`sabotenic-geoip`）。MMDB 形式のデータベースから IP アドレスの国を判定する   |
| `crates/search/`   | 全文検索インデックス（`sabotenic-search`）。文字 n-gram で候補を検索する              |
| `crates/negentropy/` | 集合の差分を求める同期プロトコル Negentropy v1（`sabotenic-negentropy`、NIP-77）    |
| `crates/relay/`    | リレー本体の実行バイナリ（`sabotenic-relay`）                                         |
| `crates/profiles/` | ほかのリレーからプロフィール（kind 0）を取り込むプログラム（`sabotenic-profiles`）      |
| `crates/devcheck/` | リポジトリ規約の検査テスト（`sabotenic-devcheck`）。コメントと非英語文字列の検出      |
| `tools/`           | 開発用 Python スクリプト（uv）                                                        |
| `config/`          | 設定サンプル（`*.example.toml`）                                                      |
| `.githooks/`       | commit 前に公開禁止文字列をブロックする検査フック                                     |
| `docs/`            | 手順とリファレンス（下の索引）                                                        |
| `HANDOFF.md`       | 現在の状況と次の作業                                                                  |

### 索引

- `docs/architecture.md`：設計の正本。リソース設計、スレッド構成、処理フロー、保存形式、対応 NIP、開発フェーズ
- `docs/setup.md`：開発環境の構築、commit 前検査の有効化、プロジェクト外に残るキャッシュ
- `docs/tools.md`：開発用ツール（参照実装リレー、適合性テスト、負荷生成ツール）の使い方とテスト根拠の一覧
- `docs/benchmarks.md`：ベンチマーク記録。計測条件と数値
- `docs/interop.md`：他実装との差異・相互運用性。仕様本文と実際の挙動が食い違う点
- `crates/<名前>/README.md`：各クレートの公開 API の使い方、設計判断、`unsafe` の前提

## 認証情報

現時点で、このプロジェクトが必要とする API キーやトークンは無い。
必要になった場合は `.env`（git 管理外）に置き、キー名と説明だけを `.env.sample` に記載する。
