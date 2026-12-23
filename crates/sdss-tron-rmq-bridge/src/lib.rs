//! Bridge between the Tron hub and a RabbitMQ exchange with
//! [CLU](https://clu.readthedocs.io) actors.
//!
//! - [`hub`] parses the lines that Tron sends to its clients.
//! - [`keywords`] converts keywords from the Tron format to JSON.
//! - [`value`] converts the JSON messages of CLU actors to keywords in the Tron format.
//! - [`message`] builds the messages published to the exchange.
//! - [`commands`] tracks the commands sent to Tron and assigns their numbers.
//! - [`client`] connects to Tron, and [`broker`] to RabbitMQ.
//! - [`bridge`] joins the two sides.
//! - [`config`] reads the configuration file.

pub mod bridge;
pub mod broker;
pub mod client;
pub mod commands;
pub mod config;
pub mod hub;
pub mod keywords;
pub mod message;
pub mod value;
