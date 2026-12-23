//! Command-line interface definition.

use std::path::PathBuf;

use clap::{Args, Parser, Subcommand};

/// Bridge between the Tron hub and a RabbitMQ exchange with CLU actors.
///
/// It makes the legacy actors connected to Tron available in RabbitMQ, and the actors
/// migrated to RabbitMQ available in Tron, so that they can be migrated in any order.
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
    Run(RunArgs),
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

/// Runs the bridge.
///
/// It connects again if the connection to Tron or RabbitMQ is lost.
#[derive(Debug, Args)]
pub struct RunArgs {
    /// YAML file with the actors.
    #[arg(short, long, env = "SDSS_TRON_RMQ_BRIDGE_CONFIG", value_name = "FILE")]
    pub config: PathBuf,

    #[command(flatten)]
    pub tron: TronArgs,

    /// Address in which to wait for Tron to connect to the migrated actors. Use `0.0.0.0` if
    /// Tron is running in another host.
    #[arg(
        long,
        env = "SDSS_TRON_RMQ_BRIDGE_LISTEN_HOST",
        value_name = "HOST",
        default_value = "127.0.0.1",
        help_heading = "Tron options"
    )]
    pub listen_host: String,

    /// URL of RabbitMQ. Prefer the environment variable if it has a password: a value given
    /// in the command line is visible to other users of the host.
    #[arg(
        long,
        env = "SDSS_TRON_RMQ_BRIDGE_RABBITMQ_URL",
        value_name = "URL",
        default_value = "amqp://guest:guest@localhost:5672/%2f",
        hide_env_values = true,
        help_heading = "RabbitMQ options"
    )]
    pub rabbitmq_url: String,

    /// Exchange shared with the actors.
    #[arg(
        long,
        env = "SDSS_TRON_RMQ_BRIDGE_EXCHANGE",
        value_name = "NAME",
        default_value = "sdss_exchange",
        help_heading = "RabbitMQ options"
    )]
    pub exchange: String,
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
