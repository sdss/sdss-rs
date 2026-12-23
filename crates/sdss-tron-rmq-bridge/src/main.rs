//! `sdss-tron-rmq-bridge`: bridge between the Tron hub and a RabbitMQ exchange.

mod cli;

use std::io::{ErrorKind, Write};

use anyhow::Context;
use clap::Parser;
use sdss_tron_rmq_bridge::client;
use sdss_tron_rmq_bridge::message::Message;
use simplelog::{ColorChoice, ConfigBuilder, LevelFilter, TermLogger, TerminalMode};
use tokio::signal::unix::{SignalKind, signal};

use crate::cli::{Cli, Command, ListenArgs};

#[tokio::main(flavor = "current_thread")]
async fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();

    let level = if cli.debug {
        LevelFilter::Debug
    } else {
        LevelFilter::Info
    };
    TermLogger::init(
        level,
        ConfigBuilder::new()
            .add_filter_allow_str(env!("CARGO_CRATE_NAME"))
            .set_thread_level(LevelFilter::Off)
            .build(),
        TerminalMode::Stderr,
        ColorChoice::Auto,
    )?;

    let mut terminate =
        signal(SignalKind::terminate()).context("failed to install the signal handler")?;
    let Command::Listen(args) = cli.command;
    tokio::select! {
        () = listen(&args) => {}
        _ = terminate.recv() => log::info!("Terminated: stopping."),
        result = tokio::signal::ctrl_c() => {
            result.context("failed to wait for the interrupt signal")?;
            log::info!("Interrupted: stopping.");
        }
    }
    Ok(())
}

/// Writes the messages to the standard output.
async fn listen(args: &ListenArgs) {
    client::listen(
        &args.tron.tron_host,
        args.tron.tron_port,
        |reply| {
            let message = Message::from(reply);
            if !args.actors.is_empty() && !args.actors.contains(&message.headers.sender) {
                return;
            }
            let line = serde_json::to_string(&message).expect("the message is valid JSON");
            if let Err(error) = writeln!(std::io::stdout(), "{line}") {
                if error.kind() == ErrorKind::BrokenPipe {
                    std::process::exit(0);
                }
                log::error!("Failed to write a message: {error}.");
            }
        },
    )
    .await;
}
