//! What the checks and the autovacuum handling need to know about tables, from the
//! system catalogues.

use std::collections::BTreeMap;

use sdss_db::TableName;
use sdss_db::postgres::Client;

/// A table (or other relation) as seen by the connected user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Relation {
    /// `pg_class.relkind`: `r` for an ordinary table, `p` for a partitioned one, etc.
    pub kind: String,
    /// Whether the user has the privileges of the owner, needed to change the storage
    /// options (`autovacuum_enabled`) and to vacuum the table.
    pub is_owner: bool,
    /// Storage options (`name=value`) of the table.
    pub options: Vec<String>,
    /// Storage options of the TOAST table, or `None` if the table has none.
    pub toast_options: Option<Vec<String>>,
}

impl Relation {
    pub fn kind_name(&self) -> &str {
        match self.kind.as_str() {
            "r" => "table",
            "p" => "partitioned table",
            "v" => "view",
            "m" => "materialized view",
            "f" => "foreign table",
            _ => "relation",
        }
    }
}

/// The given relations that exist, by name.
pub fn relations(
    client: &mut Client,
    tables: &[TableName],
) -> Result<BTreeMap<TableName, Relation>, sdss_db::postgres::Error> {
    let schemas: Vec<&str> = tables.iter().map(|t| t.schema.as_str()).collect();
    let names: Vec<&str> = tables.iter().map(|t| t.name.as_str()).collect();
    let rows = client.query(
        "SELECT n.nspname::text, c.relname::text, c.relkind::text,
                pg_has_role(c.relowner, 'USAGE'),
                coalesce(c.reloptions, '{}'::text[]),
                tc.oid IS NOT NULL,
                coalesce(tc.reloptions, '{}'::text[])
         FROM pg_class c
         JOIN pg_namespace n ON n.oid = c.relnamespace
         JOIN unnest($1::text[], $2::text[]) AS t(schema, name)
           ON t.schema = n.nspname AND t.name = c.relname
         LEFT JOIN pg_class tc ON tc.oid = c.reltoastrelid",
        &[&schemas, &names],
    )?;
    Ok(rows
        .iter()
        .map(|row| {
            let table = TableName::new(row.get::<_, String>(0), row.get::<_, String>(1));
            let relation = Relation {
                kind: row.get(2),
                is_owner: row.get(3),
                options: row.get(4),
                toast_options: row.get::<_, bool>(5).then(|| row.get(6)),
            };
            (table, relation)
        })
        .collect())
}

/// The value of a storage option in a `name=value` list, if set.
pub fn option_value<'a>(options: &'a [String], name: &str) -> Option<&'a str> {
    options.iter().find_map(|option| {
        option
            .split_once('=')
            .filter(|(key, _)| *key == name)
            .map(|(_, value)| value)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn options() {
        let options = vec![
            "fillfactor=90".to_owned(),
            "autovacuum_enabled=false".to_owned(),
        ];
        assert_eq!(
            option_value(&options, "autovacuum_enabled"),
            Some("false")
        );
        assert_eq!(option_value(&options, "autovacuum"), None);
        assert_eq!(option_value(&[], "fillfactor"), None);
    }
}
