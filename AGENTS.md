# AGENTS.md

このファイルが正本。CLAUDE.md はこれを読み込むだけのポインタ。
毎セッション丸ごと読まれるので 200 行以内に保ち、詳細は「地図」の先に書く。

特定の PC、サーバー、人だけに当てはまる指示と記録は、名前に `.local.` を含むファイルに分けてある。
git 管理外なので、無ければ飛ばす。あれば、作業の前に次のファイルを必ず読む。

@AGENTS.local.md

## プロジェクト概要

sabotenic-relay は、Nostr のリレーを Rust で一から書くプロジェクト。
小型の VPS 1 台（数コア、メモリ数 GB、SSD）の性能を使い切ることを目標にする。必要なら、OS のイメージまで専用に作る。

現在のフェーズは、リレー本体（段階 2）が動き、計測と最適化（段階 3）を進めながら、本番の環境の準備を始めたところ。進み具合と次の一手は HANDOFF.md にある。

## 環境

- 生成物、キャッシュ、ツールはプロジェクトのフォルダの中に置く。
  - cargo のビルド生成物は `.build/cargo/`、CLI は `.tools/`（`cargo install --root .tools`）、uv は `.venv/` と `.uv-cache/`、実行時のデータは `data/`。
- 使うのは Rust stable（edition 2024、下限のバージョンは `Cargo.toml` の `rust-version`）と uv（Python 3.14）。
- 本番の対象は Linux の x86_64。段階 2 までは、開発とテストを Windows と Linux の両方で通す。
  Linux だけの機能（io_uring など）は `cfg` で分ける。
- Python は開発用のツール（適合性の検査、負荷の生成、集計）に限る。リレー本体のビルドと実行を Python に依存させない。
- 導入の手順と、プロジェクトの外に残るキャッシュの一覧は `docs/setup.md`。

## よく使うコマンド

| 目的                  | コマンド                                                                               |
| --------------------- | -------------------------------------------------------------------------------------- |
| Rust のテスト         | `cargo test --workspace`                                                               |
| Rust の lint と整形   | `cargo clippy --workspace --all-targets -- -D warnings`、`cargo fmt --all --check`     |
| 計測                  | `cargo bench -p <クレート>`                                                            |
| Python のテスト、lint | `uv run pytest`、`uv run ruff check tools`                                             |

## ルール

- [MUST] このリポジトリは、公開する前提で書く。次の情報は、ファイルにも commit メッセージにも書かない。
  - サーバーを特定できる情報（事業者、プラン、ホスト名、IP アドレス、契約の番号）
  - 攻撃の手がかりになる運用の情報（ログインの入口、ユーザー名、ファイアウォールの設定、OS やカーネルのバージョン、本番の設定値、監視の入口、バックアップの場所）
  - 特定の PC や人に関する情報
  書く必要があるものは、名前に `.local.` を含むファイル（git 管理外）に置く。
  commit の前に `.githooks/` の検査が走るようにしておく（`docs/setup.md`）。
- [MUST] 秘密鍵（`nsec1...` や 16 進数の秘密鍵）、証明書の鍵、トークンをファイルに書かない。
  テストの鍵は、公開されている検査用の値か、テストの中で決まった種から作った値だけを使う。
- [MUST] 既定値はコードと `config/*.example.toml` に置く。本番の値は `*.local.*` に置く。
- [MUST] 外から来るバイト列を信用しない。大きさの上限を決めてから読み、解析の失敗は `Result` で返す。
  外からの入力で panic する経路を作らない（添字、`unwrap`、整数のあふれ、際限のない確保）。
- [MUST] `sabotenic-proto`、`sabotenic-ws`、`sabotenic-subs`、`sabotenic-geoip`、`sabotenic-search` には、入出力もランタイムも入れない（`docs/architecture.md` の「クレートの分担」）。
- [MUST] 設計を変えるときは `docs/architecture.md` を同じ commit で更新する。
- [MUST] コードとスクリプトにコメントを書かない。行コメント、ブロックコメント、文書コメント（`///`、`//!`）、Python の docstring、lint を黙らせるための指示のコメントを含む。
  リレーが返すページ（HTML、CSS、JavaScript）も同じ。
  説明は、名前、型、テストの名前で表す。足りない分は、クレートの `README.md` か `docs/` に書く。
  設定とマニフェスト（TOML、`.gitignore` など）のコメントは対象外。残ったコメントは、`cargo test` と `uv run pytest` が検出する。
- [MUST] リレーとライブラリが実行時に出す文字（ログ、誤りの文言、コマンドの出力、クライアントに返す文言）は、英語で書く。
  文書、テストの名前、設定の見本のコメント、利用者に見せるページは、日本語のまま。
  テスト以外の Rust のコードに、ASCII でない文字を含む文字列が残ると、`cargo test` が検出する（`crates/devcheck/README.md`）。
- [MUST] `unsafe` を書くときは、成り立たせている前提を、そのクレートの `README.md` の「unsafe の前提」に、場所と組にして書く。使わないクレートには `#![forbid(unsafe_code)]` を付ける。
- [SHOULD] 高速化は計測と組にして入れる。変更の前と後の数値を `docs/benchmarks.md` に記録する。
- [SHOULD] 解析や符号化には、仕様の例に加えて、性質にもとづくテスト（proptest）を書く。
- [MUST] ライセンスは MIT（`LICENSE`）。依存を足す前に、MIT のソフトウェアに組み込んで配布できるライセンスかを確認する。
  コピーレフトのもの（GPL、AGPL、LGPL など）は足さない。
- [SHOULD] 依存を足す前に、保守の状況を確認する。足した理由を commit メッセージに書く。
- commit メッセージは、絵文字 1 文字と日本語の短文（例：`🔧 購読の索引を追加`）。

## 地図

| 場所            | 中身                                                                    |
| --------------- | ----------------------------------------------------------------------- |
| `crates/proto/` | Nostr のプロトコル（`sabotenic-proto`）。イベント、フィルター、メッセージ |
| `crates/ws/`    | WebSocket（`sabotenic-ws`）。HTTP のアップグレードとフレーム            |
| `crates/store/` | 保存と問い合わせ（`sabotenic-store`）。LMDB                             |
| `crates/subs/`  | 購読の索引（`sabotenic-subs`）。届いたイベントに一致する購読を引く      |
| `crates/geoip/` | 国の判定（`sabotenic-geoip`）。MMDB 形式のデータベースから、アドレスの国を引く |
| `crates/search/` | 全文検索の索引（`sabotenic-search`）。文字の n-gram で候補を引く |
| `crates/relay/` | リレー本体の実行ファイル（`sabotenic-relay`）                           |
| `crates/devcheck/` | リポジトリの決まりを確認するテスト（`sabotenic-devcheck`）。コメントと、英語でない文字列の検出 |
| `tools/`        | 開発用の Python スクリプト（uv）                                        |
| `config/`       | 設定の見本（`*.example.toml`）                                          |
| `.githooks/`    | commit の前に、公開してはいけない文字列を止める検査                     |
| `docs/`         | 手順と参照情報（下の索引）                                              |
| `HANDOFF.md`    | 今の状態と次の一手                                                      |

### 索引

- `docs/architecture.md`：設計の正本。資源の見立て、スレッドの構成、処理の流れ、保存の形、対応する NIP、段階
- `docs/setup.md`：環境の作り方、commit 前の検査の有効化、プロジェクトの外に残るキャッシュ
- `docs/tools.md`：開発用のツール（参照用のリレー、適合性の検査、負荷の生成）の使い方と、検査の根拠の表
- `docs/benchmarks.md`：計測の記録。条件と数値
- `docs/interop.md`：ほかの実装との違い。仕様の本文と実際の動きが食い違う点
- `crates/<名前>/README.md`：そのクレートの公開 API の使い方、設計の判断、`unsafe` の前提

## 認証情報

このプロジェクトが必要とする API キーやトークンは、今のところ無い。
必要になったら `.env`（git 管理外）に置き、キー名と説明だけを `.env.sample` に書く。
