//! Configuration file.

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};

use anyhow::{Context, bail};
use serde::Deserialize;

use crate::status;

/// Contents of the configuration file.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// Actors connected to Tron that can be commanded from the exchange. The replies of all
    /// the actors are published, whether or not they are in the list.
    #[serde(default)]
    pub legacy: Vec<String>,
    /// Actors connected to RabbitMQ that are available in Tron.
    #[serde(default)]
    pub migrated: BTreeMap<String, MigratedActor>,
    /// Directory with the JSON schemas of the legacy actors. If it is relative, it is from
    /// the directory of the configuration file.
    #[serde(default)]
    pub schemas: Option<PathBuf>,
}

/// An actor connected to RabbitMQ.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MigratedActor {
    /// Port in which the bridge waits for Tron to connect to the actor.
    pub port: u16,
}

impl Config {
    pub fn read(path: &Path) -> anyhow::Result<Self> {
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("failed to read {}", path.display()))?;
        let mut config =
            Self::parse(&text).with_context(|| format!("{} is not valid", path.display()))?;
        if let (Some(schemas), Some(directory)) = (&mut config.schemas, path.parent()) {
            *schemas = directory.join(&*schemas);
        }
        Ok(config)
    }

    fn parse(text: &str) -> anyhow::Result<Self> {
        let config: Self = serde_norway::from_str(text)?;
        let mut unique = HashSet::new();
        for actor in config.legacy.iter().chain(config.migrated.keys()) {
            if !is_valid_name(actor) {
                bail!("{actor:?} is not a valid name for an actor");
            }
            if actor == status::ACTOR {
                bail!("the name {actor} is reserved for the bridge");
            }
            if !unique.insert(actor) {
                bail!("the actor {actor} is repeated");
            }
        }
        let mut ports = HashSet::new();
        for (name, actor) in &config.migrated {
            if actor.port == 0 || !ports.insert(actor.port) {
                bail!("the port of {name} is zero or repeated");
            }
        }
        Ok(config)
    }
}

/// Whether Tron accepts the name in a command.
fn is_valid_name(name: &str) -> bool {
    name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_the_actors() {
        let config =
            Config::parse("legacy: [tcc, mcp]\nmigrated:\n  cherno: { port: 19992 }\nschemas: a")
                .unwrap();
        assert_eq!(config.legacy, ["tcc", "mcp"]);
        assert_eq!(config.migrated["cherno"].port, 19992);
        assert_eq!(config.schemas, Some(PathBuf::from("a")));
        assert_eq!(Config::parse("{}").unwrap(), Config::default());
    }

    #[test]
    fn rejects_invalid_configurations() {
        for text in [
            "legacy: [tcc, tcc]",
            "legacy: ['tcc.#']",
            "legacy: ['']",
            "legacy: [2m]",
            "actors: [tcc]",
            "legacy: [tron]",
            "{legacy: [tcc], migrated: {tcc: {port: 1}}}",
            "migrated: {tcc: {port: 1}, mcp: {port: 1}}",
            "migrated: {tcc: {port: 0}}",
            "migrated: {tcc: {}}",
        ] {
            assert!(Config::parse(text).is_err(), "{text}");
        }
    }
}
