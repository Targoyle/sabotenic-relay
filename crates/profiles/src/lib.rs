#![forbid(unsafe_code)]

mod allowance;
pub mod config;
pub mod deadline;
pub mod excerpt;
pub mod fetcher;
pub mod messages;
pub mod planner;
pub mod relay;
mod remembered;
mod resolver;
pub mod selection;
#[cfg(unix)]
pub mod service;
#[cfg(unix)]
pub mod signal;
pub mod source;
pub mod tls;
pub mod wanted;
#[cfg(unix)]
pub mod wanted_socket;
