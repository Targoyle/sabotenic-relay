# 環境の作り方

## 必要なもの

| ツール | 用途                           | 確認                                |
| ------ | ------------------------------ | ----------------------------------- |
| Rust   | 本体のビルドとテスト           | `rustc --version`（下限は `Cargo.toml` の `rust-version`） |
| C のコンパイラ | LMDB と libsecp256k1 のビルド（依存クレートが自分でビルドする） | Windows は MSVC、Linux は `cc` |
| uv     | 開発用の Python ツール         | `uv --version`                      |
| git    | 履歴と、commit 前の検査        | `git --version`                     |

どれも、プロジェクトの中には入れない。入っていなければ、各自の環境の決まりに従って入れる。

## 最初にすること

clone したら、commit 前の検査を有効にする。この設定は clone ごとに要る。

```sh
git config core.hooksPath .githooks
```

検査は、プロジェクトの直下の `denylist.local.txt`（git 管理外）にある文字列が、commit の内容やメッセージに含まれていたら止める。
ファイルが無ければ何もしない。サーバーや手元の環境に関する文字列を、1 行に 1 つ書いておく。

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

ビルド生成物は `.build/cargo/` に出る（`.cargo/config.toml`）。

同じフォルダを Windows と Linux（WSL など）の両方から使うときは、Linux 側のビルド生成物を別の場所に出す。
ホストが違うと生成物が混ざるうえ、Windows のドライブの上では Linux のビルドが遅い。

```sh
export CARGO_TARGET_DIR="$HOME/workspace/sabotenic-relay/.build/cargo"
```

## Python

```sh
uv sync
uv run pytest
uv run ruff check tools
```

仮想環境は `.venv/`、キャッシュは `.uv-cache/` に置く（`pyproject.toml` の `tool.uv`）。

## ファイル記述子の上限（Linux）

リレーは、接続 1 本につきファイル記述子を 1 つ使う。
必要な数は、`limits.max_connections` ＋ ワーカーの数 × 21 ＋ 32 である（内訳は `crates/relay/README.md`）。
たとえば、接続の上限が既定の 4,096 で、ワーカーが 4 本なら 4,212 になる。

ソフトの上限は、リレーが起動時にハードの上限まで引き上げる。
設定が要るのは、ハードの上限（`ulimit -Hn` で表示する）が足りないときだけである。
足りなければ、起動時の警告に、必要な数と今の上限が出る。
その場合は、起動の仕方に合わせてハードの上限を上げるか、`limits.max_connections` を減らす。

| 起動の仕方 | 上限の決め方                                                        |
| ---------- | ------------------------------------------------------------------- |
| systemd    | ユニットの `[Service]` に `LimitNOFILE=<数>` を書く                 |
| コンテナ   | 起動のオプションで指定する（Docker なら `--ulimit nofile=<数>`）    |
| シェル     | `/etc/security/limits.conf` などで、ユーザーの `nofile` の上限を決める |

## プロジェクトの外に残るもの

| 場所                       | 中身                                   |
| -------------------------- | -------------------------------------- |
| `~/.cargo/registry/`       | cargo が取得したクレート               |
| `~/.cargo/git/`            | cargo が取得した git の依存            |
| uv の Python の置き場      | `uv` が取得した Python（取得した場合） |

それ以外の生成物は、プロジェクトのフォルダを消せば残らない。
