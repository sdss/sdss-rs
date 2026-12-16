//! General PostgreSQL tools for the SDSS databases.
//!
//! - [`Server`]: parses libpq-style connection URIs, reads passwords from `~/.pgpass`
//!   ([`pgpass`]) and connects, with TLS when the server offers it.
//! - [`catalog`]: table definitions (columns, primary keys) and comparisons between servers.
//! - [`count`]: exact and estimated table row counts.
//! - [`replication`]: queries for logical replication (subscriptions, publications,
//!   replication slots and their WAL status).
//! - [`fmt`]: human-readable formatting of numbers, sizes and durations.

pub mod catalog;
pub mod count;
pub mod fmt;
pub mod pgpass;
pub mod replication;
mod server;
mod table;

/// Re-exported so dependants use the same version of the client.
pub use postgres;
pub use server::Server;
pub use table::{TableName, quote_ident};
