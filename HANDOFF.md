# HANDOFF.md

## 現在地（2026-12-22 更新）

### 状態

- 段階 0（土台）を終えた。ワークスペース、文書、秘匿の仕組みがある。
- 設計は `docs/architecture.md` に書いた。まだ実装で確認していない見立てを含む。
- `sabotenic-proto` には、イベント、フィルター、kind の分類の型と、フィルターとの照合だけがある。
  `sabotenic-ws`、`sabotenic-store`、`sabotenic-relay` は空の骨組み。

### 動作確認済み

- `cargo test --workspace`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo fmt --all --check` が通る（Windows）。

### 未解決・進行中

- 段階 1 を進めている。`proto`（解析、直列化、検証）、`ws`、`store`、開発用の Python ツールの 4 つ。

### 次の一手

- 段階 1 の 4 つをそろえてから、段階 2（リレー本体）に入る。
- Linux でのビルドとテストを通す。

### 注意・ハマりどころ

- LMDB は、Windows ではマップの大きさのぶんだけファイルを先に確保する。テストでは小さいマップを使う。
- ビルド生成物のフォルダを Windows と Linux で共有しない（`docs/setup.md`）。

## 決めていないこと

`docs/architecture.md` の「決めていないこと」を参照。

## 直近の記録

### 2026-12-22

- プロジェクトを作った。段階と設計を決め、骨組みを置いた。

## 過去の記録

（まだ無い）
