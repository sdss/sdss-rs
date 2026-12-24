//! JSON schemas of the legacy actors, which CLU needs to load their models.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use anyhow::{Context, bail};
use serde_json::Value;

use crate::keywords::Keywords;

/// Keywords whose last value is not part of the state of the actor. Some are in all the
/// schemas because CLU adds them.
const NOT_STATE: [&str; 4] = ["text", "error", "help", "schema"];

/// The schemas, by actor.
#[derive(Debug, Default)]
pub struct Schemas(HashMap<String, Schema>);

#[derive(Debug)]
struct Schema {
    text: String,
    /// Names of the keywords, in lowercase.
    keywords: HashSet<String>,
}

impl Schemas {
    /// Reads the files `<actor>.json` in a directory. The actors without a file are ignored.
    pub fn read(directory: &Path, actors: &[String]) -> anyhow::Result<Self> {
        if !directory.is_dir() {
            bail!(
                "the directory {} does not exist",
                directory.display()
            );
        }
        let mut schemas = Self::default();
        for actor in actors {
            let path = directory.join(format!("{actor}.json"));
            if !path.exists() {
                log::warn!(
                    "There is no schema for {actor} in {}.",
                    directory.display()
                );
                continue;
            }
            std::fs::read_to_string(&path)
                .map_err(anyhow::Error::from)
                .and_then(|text| schemas.insert(actor, &text))
                .with_context(|| format!("failed to read the schema {}", path.display()))?;
        }
        Ok(schemas)
    }

    pub(crate) fn insert(&mut self, actor: &str, text: &str) -> anyhow::Result<()> {
        let schema: Value = serde_json::from_str(text)?;
        // CLU rejects the schema if it does not have these.
        let properties = match (&schema["type"], &schema["properties"]) {
            (Value::String(name), Value::Object(properties)) if name == "object" => properties,
            _ => bail!("it is not the schema of an object with properties"),
        };
        let schema = Schema {
            text: schema.to_string(),
            keywords: properties
                .keys()
                .map(|name| name.to_lowercase())
                .filter(|name| !NOT_STATE.contains(&name.as_str()))
                .collect(),
        };
        self.0.insert(actor.to_string(), schema);
        Ok(())
    }

    /// The actors that have a schema.
    pub fn actors(&self) -> impl Iterator<Item = &str> {
        self.0.keys().map(String::as_str)
    }

    /// The schema of an actor, as JSON.
    pub fn get(&self, actor: &str) -> Option<&str> {
        self.0.get(actor).map(|schema| schema.text.as_str())
    }

    /// Removes the keywords that are not part of the state of the actor.
    pub fn retain_state(&self, actor: &str, keywords: &mut Keywords) {
        if let Some(schema) = self.0.get(actor) {
            keywords.retain(|name| schema.keywords.contains(&name.to_lowercase()));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCHEMA: &str = r#"{"type": "object", "properties": {"axePos": {}, "text": {}}}"#;

    #[test]
    fn reads_the_schemas_of_the_actors() {
        let directory = std::env::temp_dir().join(format!(
            "sdss-tron-rmq-bridge-{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&directory).unwrap();
        std::fs::write(directory.join("tcc.json"), SCHEMA).unwrap();
        std::fs::write(directory.join("mcp.json"), "[]").unwrap();
        let read = |actors: &[&str]| {
            let actors: Vec<_> = actors.iter().map(ToString::to_string).collect();
            Schemas::read(&directory, &actors)
        };
        let schemas = read(&["tcc", "boss"]);
        let invalid = read(&["mcp"]);
        std::fs::remove_dir_all(&directory).unwrap();

        let schemas = schemas.unwrap();
        assert!(schemas.get("tcc").unwrap().contains("axePos"));
        assert_eq!(schemas.get("boss"), None);
        assert!(format!("{:#}", invalid.unwrap_err()).contains("mcp.json"));
        assert!(read(&[]).is_err());
    }

    #[test]
    fn retains_the_state() {
        let mut schemas = Schemas::default();
        schemas.insert("tcc", SCHEMA).unwrap();
        let mut keywords = Keywords::parse("AxePos=1,2; text=\"a\"; other=3");
        schemas.retain_state("tcc", &mut keywords);
        assert_eq!(keywords, Keywords::parse("AxePos=1,2"));
    }

    #[test]
    fn rejects_schemas_that_clu_does_not_accept() {
        for text in ["", "{}", r#"{"type": "object"}"#, r#"{"properties": {}}"#] {
            assert!(
                Schemas::default().insert("tcc", text).is_err(),
                "{text}"
            );
        }
    }
}
