//! sabotenic-relay の実行ファイル。
//!
//! 本体は、プロトコル、保存、WebSocket の 3 つのクレートがそろってから実装する。
//! 設計は `docs/architecture.md`。

fn main() {
    println!("sabotenic-relay {}", env!("CARGO_PKG_VERSION"));
}
