//! Bridge between the Tron hub and a RabbitMQ exchange with
//! [CLU](https://clu.readthedocs.io) actors.
//!
//! - [`hub`] parses the lines that Tron sends to its clients.
//! - [`keywords`] converts keywords from the Tron format to JSON.
//! - [`value`] converts the JSON messages of CLU actors to keywords in the Tron format.
//! - [`message`] builds the messages published to the exchange.
//! - [`commands`] tracks the commands sent to Tron and assigns their numbers.
//! - [`actors`] tracks the commands from Tron to the migrated actors, and their replies.
//! - [`client`] connects to Tron as a client, [`server`] waits for its connections to the
//!   migrated actors, and [`broker`] connects to RabbitMQ.
//! - [`bridge`] joins the two sides.
//! - [`config`] reads the configuration file.

pub mod actors;
pub mod bridge;
pub mod broker;
pub mod client;
pub mod commands;
pub mod config;
pub mod hub;
mod keepalive;
pub mod keywords;
pub mod message;
pub mod schemas;
pub mod server;
pub mod status;
pub mod value;
