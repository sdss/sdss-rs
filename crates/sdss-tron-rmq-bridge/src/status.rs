//! Status of the connection to Tron, published by the bridge as the actor `tron`.

use serde_json::{Value, json};

use crate::keywords::Keywords;

/// Name of the bridge as an actor in RabbitMQ.
pub const ACTOR: &str = "tron";

/// The connection to Tron.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Status {
    pub connected: bool,
    /// The actors connected to Tron, if they are known.
    pub actors: Option<Vec<String>>,
    /// The actors in the configuration file that are not connected to Tron.
    pub unavailable: Vec<String>,
}

impl Status {
    pub fn new(connected: bool, actors: Option<&[String]>, configured: &[String]) -> Self {
        let is_available = |name: &String| {
            actors.is_none_or(|actors| actors.iter().any(|actor| actor.eq_ignore_ascii_case(name)))
        };
        let unavailable = configured
            .iter()
            .filter(|name| !connected || !is_available(name));
        Self {
            connected,
            actors: actors.map(<[String]>::to_vec),
            unavailable: unavailable.cloned().collect(),
        }
    }

    pub fn keywords(&self) -> Keywords {
        let mut keywords = Keywords::default();
        keywords.insert("connected", self.connected.into());
        if let Some(actors) = &self.actors {
            keywords.insert("actors", json!(actors));
        }
        keywords.insert("unavailable", json!(self.unavailable));
        keywords
    }
}

/// Schema of the keywords of the bridge, in JSON.
pub fn schema() -> String {
    let actors = |description: &str| -> Value {
        json!({
            "type": "array",
            "items": { "type": "string" },
            "description": description,
        })
    };
    json!({
        "$schema": "http://json-schema.org/draft-07/schema#",
        "title": ACTOR,
        "type": "object",
        "properties": {
            "connected": {
                "type": "boolean",
                "description": "Whether the bridge is connected to Tron.",
            },
            "actors": actors("Actors connected to Tron."),
            "unavailable": actors("Actors used by the bridge that are not connected to Tron."),
            "version": { "type": "string", "description": "Version of the bridge." },
            "text": { "type": "string" },
            "error": { "type": "string" },
        },
        "additionalProperties": false,
    })
    .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reports_the_unavailable_actors() {
        let names =
            |names: &[&str]| -> Vec<String> { names.iter().map(ToString::to_string).collect() };
        let configured = names(&["tcc", "cherno"]);
        let actors = names(&["hub", "TCC"]);
        let status =
            |connected, actors| json!(Status::new(connected, actors, &configured).keywords());
        assert_eq!(
            status(true, Some(actors.as_slice())),
            json!({"connected": true, "actors": ["hub", "TCC"], "unavailable": ["cherno"]})
        );
        assert_eq!(
            status(true, None),
            json!({"connected": true, "unavailable": []})
        );
        assert_eq!(
            status(false, None),
            json!({"connected": false, "unavailable": ["tcc", "cherno"]})
        );
    }
}
