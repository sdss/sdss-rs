//! Lines that Tron sends to its clients.

use crate::keywords::Keywords;

/// Prefix of the sender of the replies to `keys getFor=<actor>`.
const CACHED_PREFIX: &str = "keys_";

/// A reply sent by Tron to its clients, as `<commander> <command_id> <actor> <code>
/// [<keywords>]`.
#[derive(Debug, Clone, PartialEq)]
pub struct HubReply {
    /// Who sent the command, as `program.user`, followed by the actors that the command went
    /// through. It is `.<actor>` if the reply is not to a command sent through Tron.
    pub commander: String,
    /// Number that the commander assigned to the command.
    pub command_id: u64,
    /// The actor that replies.
    pub actor: String,
    /// Type of message, in lowercase. The command is done if it is `:` or `f`.
    pub code: char,
    pub keywords: Keywords,
    /// The line, without the end of line.
    pub raw: String,
}

impl HubReply {
    /// Parses a line. Returns `None` if its header is not valid.
    pub fn parse(line: &str) -> Option<Self> {
        let line = line.trim_end_matches(['\r', '\n']);
        let (commander, rest) = split_word(line)?;
        let (command_id, rest) = split_word(rest)?;
        let (actor, rest) = split_word(rest)?;

        let mut chars = rest.trim_start().chars();
        let code = chars.next()?;
        if !(code.is_ascii_alphabetic() || matches!(code, ':' | '>' | '!')) {
            return None;
        }
        Some(Self {
            commander: commander.to_string(),
            command_id: command_id.parse().ok()?,
            actor: actor.to_string(),
            code: code.to_ascii_lowercase(),
            keywords: Keywords::parse(chars.as_str()),
            raw: line.to_string(),
        })
    }

    /// Whether the reply is to a command sent through Tron.
    pub fn is_to_command(&self) -> bool {
        !self.commander.starts_with('.')
    }

    /// The actor to which the keywords belong, and whether they are values stored by Tron
    /// requested with `keys getFor`, instead of a reply from the actor.
    pub fn sender(&self) -> (&str, bool) {
        match self.actor.strip_prefix(CACHED_PREFIX) {
            Some(actor) => (actor, true),
            None => (&self.actor, false),
        }
    }
}

/// Splits the first word from the rest of the text.
fn split_word(text: &str) -> Option<(&str, &str)> {
    text.trim_start()
        .split_once(|c: char| c.is_ascii_whitespace())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn parses_a_reply_to_a_command() {
        let line = "OBSERVER.jose_2.hartmann 711 boss I exposureState=\"IDLE\",0\r\n";
        let reply = HubReply::parse(line).unwrap();
        assert_eq!(reply.commander, "OBSERVER.jose_2.hartmann");
        assert_eq!(reply.command_id, 711);
        assert_eq!(reply.sender(), ("boss", false));
        assert_eq!(reply.code, 'i');
        assert_eq!(
            reply.keywords.get("exposureState"),
            Some(&json!(["IDLE", 0]))
        );
        assert_eq!(reply.raw, line.trim_end());
        assert!(reply.is_to_command());
    }

    #[test]
    fn parses_replies_without_keywords() {
        // Tron adds a space after the code.
        for line in ["RMQ.x 6 fliswarm : ", "RMQ.x 6 fliswarm :"] {
            let reply = HubReply::parse(line).unwrap();
            assert_eq!(reply.code, ':');
            assert!(reply.keywords.is_empty());
        }
    }

    #[test]
    fn parses_unsolicited_and_cached_replies() {
        let reply = HubReply::parse(".tcc 0 tcc i TAI=5.3").unwrap();
        assert!(!reply.is_to_command());

        let reply = HubReply::parse("RMQ.x 5 keys_tcc i TAI=5.3").unwrap();
        assert_eq!(reply.sender(), ("tcc", true));
    }

    #[test]
    fn rejects_lines_without_a_valid_header() {
        for line in [
            "",
            "tcc",
            "RMQ.x 6 fliswarm",
            "RMQ.x six fliswarm i",
            "RMQ.x 6 fliswarm 3",
        ] {
            assert_eq!(HubReply::parse(line), None, "{line:?}");
        }
    }
}
