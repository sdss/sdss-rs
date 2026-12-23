//! Command-line interface definition.

use clap::{Args, Parser, Subcommand};

/// Bridge between the Tron hub and a RabbitMQ exchange with CLU actors.
///
/// It is in development: for now it can only show the messages that it would publish.
#[derive(Debug, Parser)]
#[command(version, about, long_about)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Command,

    /// Log debug messages.
    #[arg(long, global = true)]
    pub debug: bool,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    Listen(ListenArgs),
}

/// Options to connect to Tron.
#[derive(Debug, Args)]
#[command(next_help_heading = "Tron options")]
pub struct TronArgs {
    /// Host where Tron is running.
    #[arg(
        long,
        env = "SDSS_TRON_RMQ_BRIDGE_TRON_HOST",
        value_name = "HOST",
        default_value = "localhost"
    )]
    pub tron_host: String,

    /// Port for clients that do not log in.
    #[arg(
        long,
        env = "SDSS_TRON_RMQ_BRIDGE_TRON_PORT",
        value_name = "PORT",
        default_value_t = 6093
    )]
    pub tron_port: u16,
}

/// Shows the replies received from Tron as the messages that would be published to
/// RabbitMQ, one JSON object per line.
///
/// It does not connect to RabbitMQ or send anything to Tron.
#[derive(Debug, Args)]
pub struct ListenArgs {
    #[command(flatten)]
    pub tron: TronArgs,

    /// Show only the replies from these actors, separated by commas.
    #[arg(short, long, value_name = "ACTOR", value_delimiter = ',')]
    pub actors: Vec<String>,
}
