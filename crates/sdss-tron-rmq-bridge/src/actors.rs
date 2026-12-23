//! State of the migrated actors, which are in RabbitMQ and that Tron sees as legacy actors.

use std::collections::{BTreeMap, HashMap, HashSet};

use tokio::sync::mpsc;
use uuid::Uuid;

use crate::commands::TRON_PREFIX;
use crate::server::{ActorEvent, ActorEventKind, TronCommand};
use crate::value::body_to_keywords;

/// A command from Tron, to publish to the exchange.
#[derive(Debug, Clone, PartialEq)]
pub struct OutgoingCommand {
    /// Order in which the commands were received.
    pub sequence: u64,
    pub key: CommandKey,
    pub command_string: String,
}

impl OutgoingCommand {
    pub fn routing_key(&self) -> String {
        format!("command.{}", self.key.actor)
    }
}

/// What identifies a command in the exchange. The UUID is not enough, because an actor can
/// use the UUID of a command for the ones that it sends to other actors while running it.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct CommandKey {
    pub actor: String,
    pub command_id: String,
    pub commander_id: String,
}

/// A reply received from the exchange.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ActorReply {
    pub sender: String,
    pub code: char,
    pub command_id: Option<String>,
    pub commander_id: Option<String>,
    pub internal: bool,
    /// Whether it was published by the bridge.
    pub from_tron: bool,
    pub body: String,
}

/// A command from Tron that is running.
#[derive(Debug)]
struct Running {
    sequence: u64,
    user: u64,
    number: u64,
}

/// The migrated actors.
#[derive(Debug, Default)]
pub struct Actors {
    /// Connections to each actor, by number.
    connections: BTreeMap<String, BTreeMap<u64, mpsc::Sender<String>>>,
    running: HashMap<CommandKey, Running>,
    sequence: u64,
    /// Keywords for which a warning was logged, to do it only once.
    skipped: HashSet<(String, String)>,
}

impl Actors {
    pub fn new(actors: impl IntoIterator<Item = String>) -> Self {
        Self {
            connections: actors
                .into_iter()
                .map(|actor| (actor, BTreeMap::new()))
                .collect(),
            ..Default::default()
        }
    }

    pub fn contains(&self, actor: &str) -> bool {
        self.connections.contains_key(actor)
    }

    /// The actors to which Tron is not connected.
    pub fn without_connections(&self) -> Vec<&str> {
        self.connections
            .iter()
            .filter(|(_, connections)| connections.is_empty())
            .map(|(actor, _)| actor.as_str())
            .collect()
    }

    /// The actors with commands running, and the sequence of the last command.
    pub fn running(&self) -> (HashSet<String>, u64) {
        let actors = self.running.keys().map(|key| key.actor.clone()).collect();
        (actors, self.sequence)
    }

    /// Handles what happened in a connection. Returns the command to publish, if any.
    pub fn handle_event(&mut self, event: ActorEvent) -> Option<OutgoingCommand> {
        let connections = self.connections.get_mut(&event.actor)?;
        match event.kind {
            ActorEventKind::Connected(sender) => {
                connections.insert(event.user, sender);
                None
            }
            ActorEventKind::Disconnected => {
                connections.remove(&event.user);
                // From now on, the replies to its commands are sent as not requested.
                self.running
                    .retain(|key, running| key.actor != event.actor || running.user != event.user);
                None
            }
            ActorEventKind::Command(command) => Some(self.start(event.actor, event.user, command)),
        }
    }

    fn start(&mut self, actor: String, user: u64, command: TronCommand) -> OutgoingCommand {
        // The prefix allows to restore the name if the actor uses it to command other actors.
        let commander = command.commander.as_deref().unwrap_or("unknown");
        let commander = commander.trim_start_matches('.');
        let key = CommandKey {
            command_id: Uuid::new_v4().to_string(),
            commander_id: format!("{TRON_PREFIX}{commander}.{actor}"),
            actor,
        };
        self.sequence += 1;
        self.running.insert(
            key.clone(),
            Running {
                sequence: self.sequence,
                user,
                number: command.number,
            },
        );
        OutgoingCommand {
            sequence: self.sequence,
            key,
            command_string: command.command_string,
        }
    }

    /// Sends a reply from an actor to Tron. The replies to commands that were not sent by
    /// Tron are sent as not requested, unless they are internal.
    pub fn handle_reply(&mut self, reply: ActorReply) {
        if reply.from_tron || !self.contains(&reply.sender) {
            return;
        }
        let key = reply
            .command_id
            .zip(reply.commander_id)
            .map(|(command_id, commander_id)| CommandKey {
                actor: reply.sender.clone(),
                command_id,
                commander_id,
            });
        let running = key.as_ref().and_then(|key| self.running.get(key));
        let target = running.map(|running| (running.user, running.number));
        if target.is_none() && reply.internal {
            return;
        }

        let keywords = match body_to_keywords(&reply.body) {
            Ok((keywords, skipped)) => {
                for keyword in skipped {
                    if self.skipped.insert((reply.sender.clone(), keyword.clone())) {
                        log::warn!(
                            "The keyword {}.{keyword} cannot be sent to Tron. This is only \
                             reported once.",
                            reply.sender
                        );
                    }
                }
                keywords
            }
            Err(error) => {
                log::warn!(
                    "A reply from {} has no keywords: {error:#}.",
                    reply.sender
                );
                String::new()
            }
        };
        // Tron does not recognise the line if the code is not one of these.
        let code = match reply.code.to_ascii_lowercase() {
            code @ ('d' | 'i' | 'w' | 'e' | ':' | 'f' | '>' | '!') => code,
            _ => 'i',
        };

        match target {
            Some((user, number)) => {
                self.send(
                    &reply.sender,
                    user,
                    format_line(user, number, code, &keywords),
                );
                if matches!(code, ':' | 'f')
                    && let Some(key) = key
                {
                    self.running.remove(&key);
                }
            }
            None => {
                let users: Vec<_> = self.connections[&reply.sender].keys().copied().collect();
                for user in users {
                    self.send(
                        &reply.sender,
                        user,
                        format_line(0, 0, code, &keywords),
                    );
                }
            }
        }
    }

    /// Fails a command, if it is running.
    pub fn fail(&mut self, key: &CommandKey, error: &str) {
        if let Some(running) = self.running.remove(key) {
            log::warn!(
                "A command from Tron to {} failed: {error}.",
                key.actor
            );
            // The errors do not have characters that need to be escaped.
            let line = format_line(
                running.user,
                running.number,
                'f',
                &format!("error=\"{error}\""),
            );
            self.send(&key.actor, running.user, line);
        }
    }

    /// Fails the commands for which the function returns true.
    fn fail_if(&mut self, error: &str, condition: impl Fn(&CommandKey, &Running) -> bool) {
        let keys: Vec<_> = self
            .running
            .iter()
            .filter(|(key, running)| condition(key, running))
            .map(|(key, _)| key.clone())
            .collect();
        for key in keys {
            self.fail(&key, error);
        }
    }

    pub fn fail_all(&mut self, error: &str) {
        self.fail_if(error, |_, _| true);
    }

    /// Fails the commands to actors that are not in RabbitMQ, up to the one with a sequence.
    pub fn fail_missing(&mut self, actors: &HashSet<String>, sequence: u64) {
        self.fail_if(
            "the actor was disconnected from RabbitMQ; the command may still be running",
            |key, running| actors.contains(&key.actor) && running.sequence <= sequence,
        );
    }

    /// Puts a line in the queue of a connection. If it is full, the connection is closed.
    fn send(&mut self, actor: &str, user: u64, line: String) {
        let Some(connections) = self.connections.get_mut(actor) else {
            return;
        };
        if let Some(connection) = connections.get(&user)
            && connection.try_send(line).is_err()
        {
            log::warn!("Closing a connection to {actor} that does not receive the replies.");
            connections.remove(&user);
        }
    }
}

fn format_line(user: u64, number: u64, code: char, keywords: &str) -> String {
    format!("{user} {number} {code} {keywords}")
        .trim_end()
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn connect(actors: &mut Actors, user: u64) -> mpsc::Receiver<String> {
        let (sender, lines) = mpsc::channel(10);
        actors.handle_event(event(user, ActorEventKind::Connected(sender)));
        lines
    }

    fn event(user: u64, kind: ActorEventKind) -> ActorEvent {
        ActorEvent {
            actor: "cherno".to_string(),
            user,
            kind,
        }
    }

    fn command(actors: &mut Actors, user: u64, number: u64) -> OutgoingCommand {
        let command = TronCommand {
            commander: Some("APO.jose".to_string()),
            number,
            command_string: "expose 1".to_string(),
        };
        actors
            .handle_event(event(user, ActorEventKind::Command(command)))
            .unwrap()
    }

    fn setup() -> (Actors, mpsc::Receiver<String>) {
        let mut actors = Actors::new(["cherno".to_string()]);
        assert_eq!(actors.without_connections(), ["cherno"]);
        let lines = connect(&mut actors, 1);
        assert!(actors.without_connections().is_empty());
        (actors, lines)
    }

    fn reply(key: Option<&CommandKey>, code: char, body: &str) -> ActorReply {
        ActorReply {
            sender: "cherno".to_string(),
            code,
            command_id: key.map(|key| key.command_id.clone()),
            commander_id: key.map(|key| key.commander_id.clone()),
            body: body.to_string(),
            ..Default::default()
        }
    }

    #[test]
    fn replies_to_commands_from_tron() {
        let (mut actors, mut lines) = setup();
        let mut other = connect(&mut actors, 2);
        let command = command(&mut actors, 1, 42);
        assert_eq!(command.routing_key(), "command.cherno");
        assert_eq!(command.key.commander_id, "tron.APO.jose.cherno");
        assert_eq!(command.command_string, "expose 1");

        // Internal replies are also sent if the command is from Tron.
        actors.handle_reply(ActorReply {
            internal: true,
            ..reply(Some(&command.key), '>', "{}")
        });
        actors.handle_reply(reply(
            Some(&command.key),
            ':',
            r#"{"a": [1, true]}"#,
        ));
        assert_eq!(lines.try_recv().unwrap(), "1 42 >");
        assert_eq!(lines.try_recv().unwrap(), "1 42 : a=1,T");
        assert!(other.try_recv().is_err());

        // The command is already done.
        actors.handle_reply(reply(Some(&command.key), 'i', "{}"));
        assert_eq!(lines.try_recv().unwrap(), "0 0 i");
    }

    #[test]
    fn other_replies_are_sent_to_all_the_connections() {
        let (mut actors, mut lines) = setup();
        let mut other = connect(&mut actors, 2);
        actors.handle_reply(reply(None, 'W', r#"{"text": "a b"}"#));
        actors.handle_reply(reply(None, 'x', "not JSON"));
        for lines in [&mut lines, &mut other] {
            assert_eq!(lines.try_recv().unwrap(), r#"0 0 w text="a b""#);
            assert_eq!(lines.try_recv().unwrap(), "0 0 i");
        }
    }

    #[test]
    fn some_replies_are_not_sent() {
        let (mut actors, mut lines) = setup();
        for reply in [
            // Such as the schema of the actor.
            ActorReply {
                internal: true,
                ..reply(None, ':', "{}")
            },
            // The reply to `keys getFor=cherno`.
            ActorReply {
                from_tron: true,
                ..reply(None, 'i', "{}")
            },
            ActorReply {
                sender: "tcc".to_string(),
                ..reply(None, 'i', "{}")
            },
        ] {
            actors.handle_reply(reply);
        }
        assert!(lines.try_recv().is_err());
    }

    #[test]
    fn commands_with_the_same_uuid_are_independent() {
        let (mut actors, mut lines) = setup();
        let key = command(&mut actors, 1, 42).key;
        // A command of the actor to itself, while it runs the one from Tron.
        let child = CommandKey {
            commander_id: format!("{}.cherno", key.commander_id),
            ..key.clone()
        };
        actors.handle_reply(reply(Some(&child), ':', "{}"));
        actors.handle_reply(reply(Some(&key), ':', "{}"));
        assert_eq!(lines.try_recv().unwrap(), "0 0 :");
        assert_eq!(lines.try_recv().unwrap(), "1 42 :");
    }

    #[test]
    fn commands_fail_if_the_actor_is_missing() {
        let (mut actors, mut lines) = setup();
        command(&mut actors, 1, 1);
        let (running, sequence) = actors.running();
        assert_eq!(running, HashSet::from(["cherno".to_string()]));
        command(&mut actors, 1, 2);

        actors.fail_missing(&HashSet::from(["other".to_string()]), sequence);
        assert!(lines.try_recv().is_err());
        actors.fail_missing(&running, sequence);
        assert!(lines.try_recv().unwrap().starts_with("1 1 f error="));
        assert!(lines.try_recv().is_err());
        actors.fail_all("stopped");
        assert_eq!(
            lines.try_recv().unwrap(),
            r#"1 2 f error="stopped""#
        );
        assert!(actors.running().0.is_empty());
    }

    #[test]
    fn commands_are_forgotten_if_tron_disconnects() {
        let (mut actors, _lines) = setup();
        let key = command(&mut actors, 1, 1).key;
        actors.handle_event(event(1, ActorEventKind::Disconnected));
        assert!(actors.running().0.is_empty());

        let mut lines = connect(&mut actors, 2);
        actors.handle_reply(reply(Some(&key), ':', "{}"));
        assert_eq!(lines.try_recv().unwrap(), "0 0 :");
    }

    #[test]
    fn slow_connections_are_closed() {
        let (mut actors, _lines) = setup();
        for _ in 0..11 {
            actors.handle_reply(reply(None, 'i', "{}"));
        }
        assert_eq!(actors.without_connections(), ["cherno"]);
    }
}
