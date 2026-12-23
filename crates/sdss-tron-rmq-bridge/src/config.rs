//! Configuration file.

use std::collections::HashSet;
use std::path::Path;

use anyhow::{Context, bail};
use serde::Deserialize;

/// Contents of the configuration file.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// Actors connected to Tron that can be commanded from the exchange. The replies of all
    /// the actors are published, whether or not they are in the list.
    #[serde(default)]
    pub legacy: Vec<String>,
}

impl Config {
    pub fn read(path: &Path) -> anyhow::Result<Self> {
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("failed to read {}", path.display()))?;
        Self::parse(&text).with_context(|| format!("{} is not valid", path.display()))
    }

    fn parse(text: &str) -> anyhow::Result<Self> {
        let config: Self = serde_norway::from_str(text)?;
        let mut unique = HashSet::new();
        for actor in &config.legacy {
            if !is_valid_name(actor) {
                bail!("{actor:?} is not a valid name for an actor");
            }
            if !unique.insert(actor) {
                bail!("the actor {actor} is repeated");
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
        let config = Config::parse("legacy: [tcc, mcp]").unwrap();
        assert_eq!(config.legacy, ["tcc", "mcp"]);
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
        ] {
            assert!(Config::parse(text).is_err(), "{text}");
        }
    }
}
