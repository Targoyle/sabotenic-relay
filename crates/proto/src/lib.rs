//! Nostr のプロトコルの型と処理。
//!
//! 入出力もランタイムも持たない。ここにあるものは、バイト列と値の変換、検証、照合だけをする。
//! 設計は `docs/architecture.md`。

#![forbid(unsafe_code)]

pub mod event;
pub mod filter;
pub mod kind;

pub use event::{Event, EventView, Id, Pubkey, Sig};
pub use filter::{Filter, TagFilter};
pub use kind::{KIND_DELETION, KindClass, classify};
