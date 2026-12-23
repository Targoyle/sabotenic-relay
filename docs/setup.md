# 開発環境の構築

## 必要なツール

| ツール         | 用途                                                           | 確認コマンド                                                |
| -------------- | -------------------------------------------------------------- | ----------------------------------------------------------- |
| Rust           | 本体のビルドとテスト                                           | `rustc --version`（最小サポートバージョンは `Cargo.toml` の `rust-version`） |
| C コンパイラ   | LMDB と libsecp256k1 のビルド（依存クレートが自動でビルドする） | Windows は MSVC、Linux は `cc`                              |
| uv             | 開発用 Python ツール                                           | `uv --version`                                              |
| git            | 履歴管理と commit 前検査                                       | `git --version`                                             |

いずれもプロジェクト内にはインストールしない。未導入の場合は各自の環境規約に従って導入する。

## 初期設定

clone したら commit 前検査を有効にする。この設定は clone ごとに必要である。

```sh
git config core.hooksPath .githooks
```

この検査は、プロジェクト直下の `denylist.local.txt`（git 管理外）に記載された文字列が commit 内容やメッセージに含まれていた場合に commit を中断する。
ファイルが存在しない場合は何もしない。サーバーやローカル環境に関する文字列を 1 行に 1 つ記載しておく。

```text
# 例
198.51.100.7
relay-host.example
```

## Rust

```sh
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --all --check
```

ビルド生成物は `.build/cargo/` に出力される（`.cargo/config.toml`）。

同じディレクトリを Windows と Linux（WSL など）の両方から使う場合は、Linux 側のビルド生成物を別の場所へ出力する。
ホスト OS が異なると生成物が混在するうえ、Windows ドライブ上では Linux のビルドが遅くなる。

```sh
export CARGO_TARGET_DIR="$HOME/workspace/sabotenic-relay/.build/cargo"
```

## Python

```sh
uv sync
uv run pytest
uv run ruff check tools
```

仮想環境は `.venv/`、キャッシュは `.uv-cache/` に配置される（`pyproject.toml` の `tool.uv`）。

## ファイル記述子の上限（Linux）

リレーは接続 1 本につきファイル記述子を 1 つ消費する。
必要な数は `limits.max_connections` ＋ ワーカー数 × 21 ＋ 32 である（内訳は `crates/relay/README.md`）。
たとえば接続上限が既定の 4,096、ワーカー数が 4 本なら 4,212 になる。

ソフトリミットはリレーが起動時にハードリミットまで引き上げる。
設定変更が必要なのは、ハードリミット（`ulimit -Hn` で確認）が不足している場合だけである。
不足する場合は起動時の警告に必要数と現在の上限が出力される。
その場合は起動方式に合わせてハードリミットを上げるか、`limits.max_connections` を下げる。

| 起動方式   | 上限の設定方法                                                       |
| ---------- | -------------------------------------------------------------------- |
| systemd    | ユニットファイルの `[Service]` に `LimitNOFILE=<数>` を記載する      |
| コンテナ   | 起動オプションで指定する（Docker なら `--ulimit nofile=<数>`）       |
| シェル     | `/etc/security/limits.conf` などでユーザーの `nofile` 上限を設定する |

## プロジェクト外に残るもの

| 場所                           | 内容                                   |
| ------------------------------ | -------------------------------------- |
| `~/.cargo/registry/`           | cargo が取得したクレート               |
| `~/.cargo/git/`                | cargo が取得した git 依存              |
| uv の Python 保存先ディレクトリ | `uv` が取得した Python（取得した場合） |

それ以外の生成物は、プロジェクトディレクトリを削除すれば残らない。
