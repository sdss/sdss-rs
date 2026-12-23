//! Messages published to the exchange, in the format used by CLU.

use serde::Serialize;

use crate::hub::HubReply;
use crate::keywords::Keywords;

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

/// Headers of a reply. The ones that start with `tron_` are not part of CLU.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Headers {
    pub message_code: char,
    pub commander_id: Option<String>,
    /// Only for commands sent from the exchange, since the numbers that identify the other
    /// ones are not unique.
    pub command_id: Option<String>,
    pub sender: String,
    pub internal: bool,
    pub tron_commander_id: String,
    pub tron_command_id: u64,
    /// Whether the keywords are values stored by Tron, requested with `keys getFor`.
    pub tron_cached: bool,
    /// The line sent by Tron.
    pub tron_raw: String,
}

impl From<HubReply> for Message {
    fn from(reply: HubReply) -> Self {
        let commander_id = reply.is_to_command().then(|| reply.commander.clone());
        let routing_key = commander_id
            .as_ref()
            .map(|commander| format!("reply.{commander}"))
            .filter(|key| key.len() <= MAX_ROUTING_KEY)
            .unwrap_or_else(|| BROADCAST.to_string());
        let (sender, tron_cached) = reply.sender();

        Self {
            routing_key,
            headers: Headers {
                message_code: reply.code,
                commander_id,
                command_id: None,
                sender: sender.to_string(),
                internal: false,
                tron_commander_id: reply.commander,
                tron_command_id: reply.command_id,
                tron_cached,
                tron_raw: reply.raw,
            },
            body: reply.keywords,
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn message(line: &str) -> Message {
        HubReply::parse(line).unwrap().into()
    }

    #[test]
    fn replies_to_commands_are_routed_to_the_commander() {
        let line = r#"OBSERVER.jose 12 keys_tcc I AxePos=1.5,nan"#;
        assert_eq!(
            serde_json::to_value(message(line)).unwrap(),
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
    fn other_replies_are_broadcast() {
        let message = message(".tcc 0 tcc i TAI=5.3");
        assert_eq!(message.routing_key, BROADCAST);
        assert_eq!(message.headers.commander_id, None);
        assert_eq!(message.headers.tron_commander_id, ".tcc");
    }

    #[test]
    fn long_routing_keys_are_not_used() {
        let commander = format!("a.{}", "b".repeat(300));
        let message = message(&format!("{commander} 1 tcc i"));
        assert_eq!(message.routing_key, BROADCAST);
        assert_eq!(message.headers.commander_id, Some(commander));
    }
}
