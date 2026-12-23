#![forbid(unsafe_code)]

mod client;
mod cost;
mod error;
mod exchange;
mod fingerprint;
mod frame;
mod items;
mod point;
mod reader;
mod server;
#[cfg(test)]
mod tests;
mod varint;

pub use crate::{
    client::{Client, Reconciliation},
    error::{AddError, FrameLimitError, MessageError},
    frame::FrameLimit,
    items::{ItemSet, ItemSetBuilder},
    server::Server,
};

pub type Id = [u8; ID_LEN];

pub const ID_LEN: usize = 32;
pub const PROTOCOL_VERSION: u8 = 0x61;
