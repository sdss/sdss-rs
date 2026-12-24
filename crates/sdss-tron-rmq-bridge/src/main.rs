//! `sdss-tron-rmq-bridge`: bridge between the Tron hub and a RabbitMQ exchange.

mod cli;

use std::io::{ErrorKind, Write};

use anyhow::Context;
use clap::Parser;
use sdss_tron_rmq_bridge::bridge::Options;
use sdss_tron_rmq_bridge::client::Event;
use sdss_tron_rmq_bridge::config::Config;
use sdss_tron_rmq_bridge::message::Message;
use sdss_tron_rmq_bridge::{bridge, client};
use simplelog::{ColorChoice, ConfigBuilder, LevelFilter, TermLogger, TerminalMode};
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::mpsc;

use crate::cli::{Cli, Command, ListenArgs, RunArgs};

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

    let mut interrupt =
        signal(SignalKind::interrupt()).context("failed to install the signal handler")?;
    let mut terminate =
        signal(SignalKind::terminate()).context("failed to install the signal handler")?;
    let shutdown = async move {
        tokio::select! {
            _ = interrupt.recv() => {}
            _ = terminate.recv() => {}
        }
        log::info!("Interrupted: stopping.");
    };

    match cli.command {
        Command::Run(args) => run(args, shutdown).await,
        Command::Listen(args) => {
            tokio::select! {
                () = listen(args) => {}
                () = shutdown => {}
            }
            Ok(())
        }
    }
}

async fn run(args: RunArgs, shutdown: impl Future<Output = ()>) -> anyhow::Result<()> {
    let config = Config::read(&args.config)?;
    log::info!(
        "Starting sdss-tron-rmq-bridge v{}",
        env!("CARGO_PKG_VERSION")
    );
    let join = |names: Vec<&str>| {
        if names.is_empty() {
            "none".to_string()
        } else {
            names.join(", ")
        }
    };
    log::info!(
        "Legacy actors: {}. Migrated actors: {}.",
        join(config.legacy.iter().map(String::as_str).collect()),
        join(config.migrated.keys().map(String::as_str).collect())
    );
    let options = Options {
        config,
        tron_host: args.tron.tron_host,
        tron_port: args.tron.tron_port,
        listen_host: args.listen_host,
        rabbitmq_url: args.rabbitmq_url,
        exchange: args.exchange,
    };
    bridge::run(options, shutdown).await
}

/// Writes the messages to the standard output.
async fn listen(args: ListenArgs) {
    let (sender, mut events) = mpsc::channel(1);
    tokio::spawn(async move {
        client::run(&args.tron.tron_host, args.tron.tron_port, sender).await;
    });
    while let Some(event) = events.recv().await {
        let Event::Reply(reply) = event else {
            continue;
        };
        let message = Message::new(reply, None);
        if !args.actors.is_empty() && !args.actors.contains(&message.headers.sender) {
            continue;
        }
        let line = serde_json::to_string(&message).expect("the message is valid JSON");
        if let Err(error) = writeln!(std::io::stdout(), "{line}") {
            if error.kind() == ErrorKind::BrokenPipe {
                return;
            }
            log::error!("Failed to write a message: {error}.");
        }
    }
}
