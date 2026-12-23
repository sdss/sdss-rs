//! The bridge between Tron and RabbitMQ.

use std::future::Future;
use std::pin::{Pin, pin};

use tokio::sync::mpsc;

use crate::broker::{Broker, Settings, read_command};
use crate::client::{self, Event};
use crate::commands::{Command, Commands};
use crate::message::Message;

/// Number of replies from Tron that can be waiting to be processed.
const MAX_QUEUED_EVENTS: usize = 1024;

/// Runs the bridge until `shutdown` completes. It connects again if any of the two
/// connections is lost.
///
/// It fails if RabbitMQ rejects the first connection.
pub async fn run(
    tron_host: String,
    tron_port: u16,
    settings: Settings,
    shutdown: impl Future<Output = ()>,
) -> anyhow::Result<()> {
    let mut shutdown = pin!(shutdown);
    let mut broker = tokio::select! {
        result = Broker::connect(&settings, true) => Some(result?),
        () = &mut shutdown => return Ok(()),
    };
    // Only used while the broker is not connected.
    let reconnect = || -> Pin<Box<dyn Future<Output = anyhow::Result<Broker>> + Send + '_>> {
        Box::pin(Broker::connect(&settings, false))
    };
    let mut connecting = reconnect();

    let (sender, mut events) = mpsc::channel(MAX_QUEUED_EVENTS);
    let client = tokio::spawn(async move { client::run(&tron_host, tron_port, sender).await });

    let mut state = State::default();
    let mut n_lost = 0_u64;
    loop {
        let messages = tokio::select! {
            () = &mut shutdown => break,
            Some(event) = events.recv() => state.handle_event(event),
            result = next_command(broker.as_mut()) => match result {
                Ok(command) => command.map(|command| state.handle_command(command)).into_iter().flatten().collect(),
                Err(error) => {
                    log::warn!("The connection to RabbitMQ was lost: {error:#}.");
                    broker = None;
                    connecting = reconnect();
                    continue;
                }
            },
            result = &mut connecting, if broker.is_none() => {
                broker = Some(result?);
                if n_lost > 0 {
                    log::warn!("{n_lost} replies were not published while disconnected.");
                    n_lost = 0;
                }
                continue;
            }
        };
        for message in messages {
            let Some(current) = &broker else {
                n_lost += 1;
                continue;
            };
            if let Err(error) = current.publish(&message).await {
                log::warn!("The connection to RabbitMQ was lost: {error:#}.");
                n_lost += 1;
                broker = None;
                connecting = reconnect();
            }
        }
    }

    client.abort();
    if let Some(broker) = broker {
        for message in state.fail_all("the bridge to Tron was stopped") {
            if let Err(error) = broker.publish(&message).await {
                log::warn!("Failed to report a command as failed: {error:#}.");
                return Ok(());
            }
        }
        broker.close().await;
    }
    Ok(())
}

/// Waits for the next message, which may not be a valid command.
async fn next_command(broker: Option<&mut Broker>) -> anyhow::Result<Option<Command>> {
    let Some(broker) = broker else {
        return std::future::pending().await;
    };
    let delivery = broker.next().await?;
    let command = read_command(&delivery);
    if command.is_none() {
        log::warn!(
            "Ignoring a message to {} that is not a command.",
            delivery.routing_key
        );
    }
    Ok(command)
}

/// State of the bridge. Its methods return the messages to publish.
#[derive(Default)]
struct State {
    /// Where to put the lines for Tron, if it is connected.
    tron: Option<mpsc::Sender<String>>,
    commands: Commands,
}

impl State {
    fn handle_event(&mut self, event: Event) -> Vec<Message> {
        match event {
            Event::Connected(tron) => {
                self.tron = Some(tron);
                Vec::new()
            }
            Event::Disconnected => {
                self.tron = None;
                self.fail_all("the connection to Tron was lost")
            }
            Event::Reply(reply) => {
                // Tron does not finish the commands of an actor that disconnects.
                let disconnected = reply
                    .connected_actors()
                    .map(|actors| self.commands.remove_disconnected(&actors))
                    .unwrap_or_default();
                let command = self.commands.find(&reply);
                let mut messages = vec![Message::new(reply, command)];
                messages.extend(
                    disconnected.into_iter().map(|command| {
                        interrupted(command, "the actor was disconnected from Tron")
                    }),
                );
                messages
            }
        }
    }

    /// Sends a command to Tron. If it is not possible, the command fails immediately, since
    /// it could be dangerous to run it later.
    fn handle_command(&mut self, command: Command) -> Option<Message> {
        log::log!(
            if command.internal {
                log::Level::Debug
            } else {
                log::Level::Info
            },
            "Command from {}: {} {}",
            command.commander_id.as_deref().unwrap_or("unknown"),
            command.actor,
            command.command_string
        );

        let fail = |command, error: &str| {
            log::warn!("Command not sent: {error}.");
            Some(Message::failure(command, error))
        };
        if command.command_string.contains(['\r', '\n']) {
            return fail(command, "commands cannot have more than one line");
        }
        // Sent by CLU to load the model of an actor. It is not a command of legacy actors.
        if command.command_string.trim() == "get_schema" {
            return fail(
                command,
                "the schema of the actor is not available",
            );
        }
        let Some(tron) = &self.tron else {
            return fail(command, "Tron is not connected");
        };
        let Some((number, line)) = self.commands.start(command.clone()) else {
            return fail(command, "there are too many commands running");
        };
        if tron.try_send(line).is_err() {
            self.commands.remove(number);
            return fail(command, "the command could not be sent to Tron");
        }
        None
    }

    fn fail_all(&mut self, reason: &str) -> Vec<Message> {
        self.commands
            .remove_all()
            .into_iter()
            .map(|command| interrupted(command, reason))
            .collect()
    }
}

/// Creates the message for a command that was sent but whose result will not be known.
fn interrupted(command: Command, reason: &str) -> Message {
    Message::failure(
        command,
        &format!("{reason}; the command may still be running"),
    )
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;
    use crate::hub::HubReply;

    fn command(command_string: &str) -> Command {
        Command {
            actor: "tcc".to_string(),
            command_string: command_string.to_string(),
            command_id: Some("uuid".to_string()),
            commander_id: Some("boson.tcc".to_string()),
            internal: false,
        }
    }

    fn connected() -> (State, mpsc::Receiver<String>) {
        let mut state = State::default();
        let (sender, lines) = mpsc::channel(1);
        assert!(state.handle_event(Event::Connected(sender)).is_empty());
        (state, lines)
    }

    fn reply(line: &str) -> Event {
        Event::Reply(HubReply::parse(line).unwrap())
    }

    fn assert_failed(message: &Message, error: &str) {
        assert_eq!(message.headers.message_code, 'f');
        assert_eq!(
            message.headers.command_id.as_deref(),
            Some("uuid")
        );
        let text = message.body.get("error").and_then(Value::as_str).unwrap();
        assert!(text.contains(error), "{text}");
    }

    #[test]
    fn replies_are_matched_to_the_commands() {
        let (mut state, mut lines) = connected();
        assert_eq!(state.handle_command(command("axis status")), None);
        assert_eq!(
            lines.try_recv().unwrap(),
            "RMQ.boson 1 tcc axis status"
        );

        let messages = state.handle_event(reply("RMQ.boson 1 tcc : a=1"));
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].routing_key, "reply.boson.tcc");
        assert_eq!(messages[0].body.get("a"), Some(&json!(1)));
        assert!(state.fail_all("").is_empty());
    }

    #[test]
    fn commands_that_cannot_be_sent_fail() {
        let mut state = State::default();
        let message = state.handle_command(command("status")).unwrap();
        assert_failed(&message, "Tron is not connected");

        let (mut state, mut lines) = connected();
        let message = state
            .handle_command(command("a\nx.y 1 hub restart!"))
            .unwrap();
        assert_failed(&message, "more than one line");
        let message = state.handle_command(command("get_schema")).unwrap();
        assert_failed(&message, "schema");
        assert!(lines.try_recv().is_err());

        // The channel has space for only one line.
        assert_eq!(state.handle_command(command("status")), None);
        let message = state.handle_command(command("status")).unwrap();
        assert_failed(&message, "could not be sent");
        assert_eq!(state.fail_all("").len(), 1);
    }

    #[test]
    fn running_commands_fail_if_tron_disconnects() {
        let (mut state, _lines) = connected();
        state.handle_command(command("status"));
        let messages = state.handle_event(Event::Disconnected);
        assert_eq!(messages.len(), 1);
        assert_failed(&messages[0], "connection to Tron was lost");

        let message = state.handle_command(command("status")).unwrap();
        assert_failed(&message, "Tron is not connected");
    }

    #[test]
    fn running_commands_fail_if_the_actor_disconnects() {
        let (mut state, _lines) = connected();
        state.handle_command(command("status"));
        let messages = state.handle_event(reply(r#".hub 0 hub i Actors="hub","tcc""#));
        assert_eq!(messages.len(), 1);
        let messages = state.handle_event(reply(r#".hub 0 hub i Actors="hub","keys""#));
        assert_eq!(messages.len(), 2);
        assert_eq!(messages[0].headers.sender, "hub");
        assert_failed(&messages[1], "disconnected from Tron");
    }
}
