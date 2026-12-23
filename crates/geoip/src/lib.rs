#![forbid(unsafe_code)]

#[cfg(feature = "compose")]
pub mod compose;
mod country;
mod database;
mod error;
mod fields;
mod metadata;
mod tree;

pub use country::CountryCode;
pub use database::CountryDatabase;
pub use error::DatabaseError;
