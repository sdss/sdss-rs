//! Messages published to the exchange, in the format used by CLU.

use serde::Serialize;
use serde_json::Value;

use crate::commands::Command;
use crate::hub::HubReply;
use crate::keywords::Keywords;
use crate::status;

const BROADCAST: &str = "reply.broadcast";

/// Maximum length of a routing key, in bytes, set by the AMQP protocol.
const MAX_ROUTING_KEY: usize = 255;

/// A reply to publish to the exchange.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Message {
    pub routing_key: String,
    pub headers: Headers,
    pub body: Keywords,
}

/// Headers of a reply.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Headers {
    pub message_code: char,
    pub commander_id: Option<String>,
    /// Only for commands sent from the exchange, since the numbers that identify the other
    /// ones are not unique.
    pub command_id: Option<String>,
    pub sender: String,
    pub internal: bool,
    /// Only for the replies received from Tron.
    #[serde(flatten)]
    pub tron: Option<TronHeaders>,
}

/// Headers with information from Tron, which are not part of CLU.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TronHeaders {
    #[serde(rename = "tron_commander_id")]
    pub commander_id: String,
    #[serde(rename = "tron_command_id")]
    pub command_id: u64,
    /// Whether the keywords are values stored by Tron, requested with `keys getFor`.
    #[serde(rename = "tron_cached")]
    pub cached: bool,
    /// The line sent by Tron.
    #[serde(rename = "tron_raw")]
    pub raw: String,
}

impl Message {
    /// Creates the message for a reply from Tron. If it is to a command sent from the
    /// exchange, `command` must be that command.
    pub fn new(reply: HubReply, command: Option<Command>) -> Self {
        let (commander_id, command_id, internal) = match command {
            Some(command) => (
                command.commander_id,
                command.command_id,
                command.internal,
            ),
            None => {
                let commander = reply.is_to_command().then(|| reply.commander.clone());
                (commander, None, false)
            }
        };
        let (sender, cached) = reply.sender();
        Self {
            routing_key: routing_key(commander_id.as_deref()),
            headers: Headers {
                message_code: reply.code,
                commander_id,
                command_id,
                sender: sender.to_string(),
                internal,
                tron: Some(TronHeaders {
                    commander_id: reply.commander,
                    command_id: reply.command_id,
                    cached,
                    raw: reply.raw,
                }),
            },
            body: reply.keywords,
        }
    }

    /// Creates a message from the bridge for all the clients.
    pub fn broadcast(code: char, body: Keywords) -> Self {
        Self {
            routing_key: BROADCAST.to_string(),
            headers: Headers {
                message_code: code,
                commander_id: None,
                command_id: None,
                sender: status::ACTOR.to_string(),
                internal: false,
                tron: None,
            },
            body,
        }
    }

    /// Creates the message that tells the commander that a command failed, on behalf of the
    /// actor.
    pub fn failure(command: Command, error: &str) -> Self {
        Self::finish(command, 'f', text("error", error))
    }

    /// Creates the message that finishes a `get_schema` command, on behalf of the actor.
    pub fn schema(command: Command, schema: &str) -> Self {
        Self::finish(command, ':', text("schema", schema))
    }

    /// Creates the message that finishes a command, on behalf of the actor.
    pub fn finish(command: Command, code: char, body: Keywords) -> Self {
        Self {
            routing_key: routing_key(command.commander_id.as_deref()),
            headers: Headers {
                message_code: code,
                commander_id: command.commander_id,
                command_id: command.command_id,
                sender: command.actor,
                internal: command.internal,
                tron: None,
            },
            body,
        }
    }
}

/// Creates a keyword with a string.
pub fn text(keyword: &str, value: &str) -> Keywords {
    let mut keywords = Keywords::default();
    keywords.insert(keyword, Value::String(value.to_string()));
    keywords
}

fn routing_key(commander_id: Option<&str>) -> String {
    commander_id
        .map(|commander| format!("reply.{commander}"))
        .filter(|key| key.len() <= MAX_ROUTING_KEY)
        .unwrap_or_else(|| BROADCAST.to_string())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn message(line: &str, command: Option<Command>) -> Message {
        Message::new(HubReply::parse(line).unwrap(), command)
    }

    fn command() -> Command {
        Command {
            actor: "tcc".to_string(),
            command_string: "status".to_string(),
            command_id: Some("uuid".to_string()),
            commander_id: Some("boson.tcc".to_string()),
            internal: true,
        }
    }

    #[test]
    fn replies_to_commands_are_routed_to_the_commander() {
        let line = "OBSERVER.jose 12 keys_tcc I AxePos=1.5,nan";
        assert_eq!(
            serde_json::to_value(message(line, None)).unwrap(),
            json!({
                "routing_key": "reply.OBSERVER.jose",
                "headers": {
                    "message_code": "i",
                    "commander_id": "OBSERVER.jose",
                    "command_id": null,
                    "sender": "tcc",
                    "internal": false,
                    "tron_commander_id": "OBSERVER.jose",
                    "tron_command_id": 12,
                    "tron_cached": true,
                    "tron_raw": line,
                },
                "body": {"AxePos": [1.5, null]},
            })
        );
    }

    #[test]
    fn replies_to_commands_from_the_exchange_have_their_original_ids() {
        let message = message("RMQ.boson 60000 tcc : a=1", Some(command()));
        assert_eq!(message.routing_key, "reply.boson.tcc");
        assert_eq!(
            message.headers.commander_id.as_deref(),
            Some("boson.tcc")
        );
        assert_eq!(
            message.headers.command_id.as_deref(),
            Some("uuid")
        );
        assert!(message.headers.internal);
        assert_eq!(
            message.headers.tron.unwrap().commander_id,
            "RMQ.boson"
        );
    }

    #[test]
    fn other_replies_are_broadcast() {
        let message = message(".tcc 0 tcc i TAI=5.3", None);
        assert_eq!(message.routing_key, BROADCAST);
        assert_eq!(message.headers.commander_id, None);
        assert_eq!(message.headers.tron.unwrap().commander_id, ".tcc");
    }

    #[test]
    fn long_routing_keys_are_not_used() {
        let commander = format!("a.{}", "b".repeat(300));
        let message = message(&format!("{commander} 1 tcc i"), None);
        assert_eq!(message.routing_key, BROADCAST);
        assert_eq!(message.headers.commander_id, Some(commander));
    }

    #[test]
    fn failures_are_sent_by_the_actor() {
        assert_eq!(
            serde_json::to_value(Message::failure(command(), "no")).unwrap(),
            json!({
                "routing_key": "reply.boson.tcc",
                "headers": {
                    "message_code": "f",
                    "commander_id": "boson.tcc",
                    "command_id": "uuid",
                    "sender": "tcc",
                    "internal": true,
                },
                "body": {"error": "no"},
            })
        );
    }
}
