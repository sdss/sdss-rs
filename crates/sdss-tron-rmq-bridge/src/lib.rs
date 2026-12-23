//! Bridge between the Tron hub and a RabbitMQ exchange with
//! [CLU](https://clu.readthedocs.io) actors.
//!
//! - [`hub`] parses the lines that Tron sends to its clients.
//! - [`keywords`] converts keywords from the Tron format to JSON.
//! - [`value`] converts the JSON messages of CLU actors to keywords in the Tron format.
//! - [`message`] builds the messages published to the exchange.
//! - [`client`] connects to Tron and receives its output.

pub mod client;
pub mod hub;
pub mod keywords;
pub mod message;
pub mod value;
