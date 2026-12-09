//! Table definitions from the system catalogues.

use std::collections::BTreeMap;

use postgres::Client;

use crate::TableName;

/// A table column.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Column {
    pub name: String,
    /// Type as shown by `format_type`, e.g. `bigint` or `character varying(32)`.
    pub data_type: String,
}

/// Columns of the given tables, in definition order. Tables that do not exist are absent
/// from the result.
pub fn table_columns(
    client: &mut Client,
    tables: &[TableName],
) -> Result<BTreeMap<TableName, Vec<Column>>, postgres::Error> {
    let schemas: Vec<&str> = tables.iter().map(|t| t.schema.as_str()).collect();
    let names: Vec<&str> = tables.iter().map(|t| t.name.as_str()).collect();
    let rows = client.query(
        "SELECT n.nspname::text, c.relname::text, a.attname::text,
                format_type(a.atttypid, a.atttypmod)
         FROM pg_attribute a
         JOIN pg_class c ON c.oid = a.attrelid
         JOIN pg_namespace n ON n.oid = c.relnamespace
         JOIN unnest($1::text[], $2::text[]) AS t(schema, name)
           ON t.schema = n.nspname AND t.name = c.relname
         WHERE a.attnum > 0 AND NOT a.attisdropped
         ORDER BY n.nspname, c.relname, a.attnum",
        &[&schemas, &names],
    )?;

    let mut columns: BTreeMap<TableName, Vec<Column>> = BTreeMap::new();
    for row in &rows {
        let table = TableName::new(row.get::<_, String>(0), row.get::<_, String>(1));
        columns.entry(table).or_default().push(Column {
            name: row.get(2),
            data_type: row.get(3),
        });
    }
    Ok(columns)
}

/// Columns of the primary key of a table, in key order. `None` if the table has no
/// primary key or does not exist.
pub fn primary_key(
    client: &mut Client,
    table: &TableName,
) -> Result<Option<Vec<String>>, postgres::Error> {
    let rows = client.query(
        "SELECT a.attname::text
         FROM pg_index i
         JOIN pg_class c ON c.oid = i.indrelid
         JOIN pg_namespace n ON n.oid = c.relnamespace
         CROSS JOIN LATERAL unnest(i.indkey::int2[]) WITH ORDINALITY AS k(attnum, ord)
         JOIN pg_attribute a ON a.attrelid = c.oid AND a.attnum = k.attnum
         WHERE i.indisprimary AND n.nspname = $1 AND c.relname = $2
         ORDER BY k.ord",
        &[&table.schema, &table.name],
    )?;
    let columns: Vec<String> = rows.iter().map(|row| row.get(0)).collect();
    Ok((!columns.is_empty()).then_some(columns))
}

/// Differences between the columns of a table on two servers, by column name.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ColumnDiff {
    /// Columns on the source but not on the target.
    pub missing_on_target: Vec<String>,
    /// Columns on the target but not on the source.
    pub extra_on_target: Vec<String>,
    /// Columns whose types differ: `(name, source type, target type)`.
    pub type_mismatches: Vec<(String, String, String)>,
}

impl ColumnDiff {
    pub fn compare(source: &[Column], target: &[Column]) -> Self {
        let target_types: BTreeMap<&str, &str> = target
            .iter()
            .map(|c| (c.name.as_str(), c.data_type.as_str()))
            .collect();
        let source_names: Vec<&str> = source.iter().map(|c| c.name.as_str()).collect();

        let mut diff = Self::default();
        for column in source {
            match target_types.get(column.name.as_str()) {
                None => diff.missing_on_target.push(column.name.clone()),
                Some(&target_type) if target_type != column.data_type => {
                    diff.type_mismatches.push((
                        column.name.clone(),
                        column.data_type.clone(),
                        target_type.to_owned(),
                    ));
                }
                Some(_) => {}
            }
        }
        diff.extra_on_target = target
            .iter()
            .filter(|c| !source_names.contains(&c.name.as_str()))
            .map(|c| c.name.clone())
            .collect();
        diff
    }

    pub fn is_empty(&self) -> bool {
        self.missing_on_target.is_empty()
            && self.extra_on_target.is_empty()
            && self.type_mismatches.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn col(name: &str, data_type: &str) -> Column {
        Column {
            name: name.into(),
            data_type: data_type.into(),
        }
    }

    #[test]
    fn identical() {
        let cols = [col("pk", "bigint"), col("name", "text")];
        assert!(ColumnDiff::compare(&cols, &cols).is_empty());
    }

    #[test]
    fn differences() {
        let source = [col("pk", "bigint"), col("new", "text"), col("x", "integer")];
        let target = [
            col("pk", "bigint"),
            col("x", "bigint"),
            col("local", "text"),
        ];
        let diff = ColumnDiff::compare(&source, &target);
        assert_eq!(diff.missing_on_target, ["new"]);
        assert_eq!(diff.extra_on_target, ["local"]);
        assert_eq!(
            diff.type_mismatches,
            [(
                "x".to_owned(),
                "integer".to_owned(),
                "bigint".to_owned()
            )]
        );
    }
}
