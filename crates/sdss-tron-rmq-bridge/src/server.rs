//! Servers that pose as the migrated actors, to which Tron connects.
//!
//! The protocol is the one of `LegacyActor` in CLU. Tron sends `[<commander>] <number>
//! <command>`, and the actor replies `<user> <number> <code> [<keywords>]`, where the user is
//! the number that the actor assigned to the connection, or 0 if the reply is for all.

use std::io;

use anyhow::Context;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use crate::keepalive;

/// Number of lines that can be waiting to be sent to a connection.
const MAX_QUEUED_LINES: usize = 1024;

/// Something that happened in a connection to a migrated actor.
#[derive(Debug)]
pub struct ActorEvent {
    pub actor: String,
    /// Number of the connection, different for each one to the same actor.
    pub user: u64,
    pub kind: ActorEventKind,
}

#[derive(Debug)]
pub enum ActorEventKind {
    /// The lines put in the channel are sent. The connection is closed when the channel is.
    Connected(mpsc::Sender<String>),
    Command(TronCommand),
    Disconnected,
}

/// A command from Tron to a migrated actor.
#[derive(Debug, Clone, PartialEq)]
pub struct TronCommand {
    pub commander: Option<String>,
    pub number: u64,
    pub command_string: String,
}

impl TronCommand {
    /// Parses a line. Returns `None` if it is empty.
    fn parse(line: &str) -> Option<Self> {
        let mut rest = line.trim();
        if rest.is_empty() {
            return None;
        }
        let mut commander = None;
        let (word, tail) = split_word(rest);
        // A name without a period cannot be distinguished from the command.
        if word.contains('.') && is_commander(word) {
            commander = Some(word.to_string());
            rest = tail;
        }
        let (word, tail) = split_word(rest);
        let number = word.parse().ok();
        if number.is_some() {
            rest = tail;
        }
        Some(Self {
            commander,
            number: number.unwrap_or(0),
            command_string: rest.to_string(),
        })
    }
}

fn split_word(text: &str) -> (&str, &str) {
    text.split_once(|c: char| c.is_ascii_whitespace())
        .map_or((text, ""), |(word, rest)| {
            (word, rest.trim_start())
        })
}

/// Whether the word is valid as a commander. It can start with a period, as in `.hub`.
fn is_commander(word: &str) -> bool {
    word.chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.'))
        && word.chars().any(|c| c.is_ascii_alphabetic())
}

/// Waits for connections to an actor and puts what happens in the channel, until the task is
/// aborted. Aborting it does not close the connections already established.
pub async fn listen(
    actor: String,
    host: &str,
    port: u16,
    events: mpsc::Sender<ActorEvent>,
) -> anyhow::Result<JoinHandle<()>> {
    let listener = TcpListener::bind((host, port))
        .await
        .with_context(|| format!("failed to listen on {host}:{port} for {actor}"))?;
    log::info!("Waiting for Tron to connect to {actor} on {host}:{port}.");

    Ok(tokio::spawn(async move {
        let mut user = 0;
        loop {
            let (stream, address) = match listener.accept().await {
                Ok(connection) => connection,
                Err(error) => {
                    // For example, if there are too many open files.
                    log::error!("Failed to accept a connection to {actor}: {error}.");
                    tokio::time::sleep(std::time::Duration::from_secs(1)).await;
                    continue;
                }
            };
            user += 1;
            log::info!("{address} connected to {actor}.");
            let connection = Connection {
                actor: actor.clone(),
                user,
                events: events.clone(),
            };
            tokio::spawn(connection.run(stream));
        }
    }))
}

struct Connection {
    actor: String,
    user: u64,
    events: mpsc::Sender<ActorEvent>,
}

impl Connection {
    async fn run(self, stream: TcpStream) {
        let result = self.exchange(stream).await;
        match result {
            Ok(()) => log::info!("A connection to {} was closed.", self.actor),
            Err(error) => log::warn!(
                "A connection to {} was lost: {error}.",
                self.actor
            ),
        }
        self.send(ActorEventKind::Disconnected).await;
    }

    /// Returns false if nobody is receiving the events.
    async fn send(&self, kind: ActorEventKind) -> bool {
        let event = ActorEvent {
            actor: self.actor.clone(),
            user: self.user,
            kind,
        };
        self.events.send(event).await.is_ok()
    }

    async fn exchange(&self, stream: TcpStream) -> io::Result<()> {
        keepalive::enable(&stream)?;
        let (reader, mut writer) = stream.into_split();
        // Tron waits for a reply to know the number of the connection.
        let greeting = format!("{0} 0 i yourUserID={0}\n", self.user);
        writer.write_all(greeting.as_bytes()).await?;

        let (sender, mut lines) = mpsc::channel::<String>(MAX_QUEUED_LINES);
        if !self.send(ActorEventKind::Connected(sender)).await {
            return Ok(());
        }
        let read = async {
            let mut reader = BufReader::new(reader);
            let mut line = Vec::new();
            while reader.read_until(b'\n', &mut line).await? > 0 {
                if let Some(command) = TronCommand::parse(&String::from_utf8_lossy(&line))
                    && !self.send(ActorEventKind::Command(command)).await
                {
                    // Continue until all the lines are sent.
                    return std::future::pending().await;
                }
                line.clear();
            }
            Ok(())
        };
        let write = async {
            while let Some(line) = lines.recv().await {
                writer.write_all(format!("{line}\n").as_bytes()).await?;
            }
            writer.shutdown().await
        };
        tokio::select! {
            result = read => result,
            result = write => result,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_commands() {
        for (line, commander, number, command_string) in [
            (
                "client.v1 3 expose 1\r\n",
                Some("client.v1"),
                3,
                "expose 1",
            ),
            (".hub 1 ping\n", Some(".hub"), 1, "ping"),
            (
                "APO.Jose_2.hal 12  a  b ",
                Some("APO.Jose_2.hal"),
                12,
                "a  b",
            ),
            ("7 status", None, 7, "status"),
            ("status", None, 0, "status"),
            ("goto 1.5 2", None, 0, "goto 1.5 2"),
            ("1.5 2", None, 0, "1.5 2"),
            (".hub 1", Some(".hub"), 1, ""),
        ] {
            assert_eq!(
                TronCommand::parse(line),
                Some(TronCommand {
                    commander: commander.map(str::to_string),
                    number,
                    command_string: command_string.to_string(),
                }),
                "{line:?}"
            );
        }
        assert_eq!(TronCommand::parse(" \r\n"), None);
    }
}
