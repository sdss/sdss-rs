//! Creating on the destination a table that only exists on the source.
//!
//! The table gets the columns of the source table, with their types and `NOT NULL`, and
//! its primary key, unique and exclusion constraints and indexes. Foreign keys, column
//! defaults (which may refer to sequences that don't exist on the destination), check
//! constraints, triggers and storage options are not copied.

use sdss_db::postgres::Client;
use sdss_db::{TableName, quote_ident};

/// The statements that create a table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TableDdl {
    /// `CREATE TABLE` with the columns.
    pub create: String,
    /// Adds the primary key. Run before copying, since it's used to skip existing rows.
    pub primary_key: Option<String>,
    /// Other constraints and indexes. Run after copying, which is much faster than
    /// maintaining them during the copy.
    pub indexes: Vec<String>,
}

impl TableDdl {
    /// Reads the definition of `table` on the source.
    pub fn from_source(
        source: &mut Client,
        table: &TableName,
    ) -> Result<Self, sdss_db::postgres::Error> {
        let columns = source.query(
            "SELECT a.attname::text, format_type(a.atttypid, a.atttypmod), a.attnotnull
             FROM pg_attribute a
             WHERE a.attrelid = $1::text::regclass AND a.attnum > 0 AND NOT a.attisdropped
             ORDER BY a.attnum",
            &[&table.quoted()],
        )?;
        let columns: Vec<String> = columns
            .iter()
            .map(|row| {
                let not_null = if row.get(2) { " NOT NULL" } else { "" };
                format!(
                    "{} {}{not_null}",
                    quote_ident(row.get(0)),
                    row.get::<_, String>(1)
                )
            })
            .collect();
        let create = format!(
            "CREATE TABLE {} ({})",
            table.quoted(),
            columns.join(", ")
        );

        // Indexes, with the constraint they implement, if any. Constraints are created
        // with ALTER TABLE so that they are constraints on the destination too.
        let indexes = source.query(
            "SELECT pg_get_indexdef(i.indexrelid), con.contype::text, con.conname::text,
                    pg_get_constraintdef(con.oid)
             FROM pg_index i
             LEFT JOIN pg_constraint con
               ON con.conindid = i.indexrelid AND con.conrelid = i.indrelid
              AND con.contype IN ('p', 'u', 'x')
             WHERE i.indrelid = $1::text::regclass
             ORDER BY con.contype = 'p' DESC NULLS LAST, i.indexrelid",
            &[&table.quoted()],
        )?;
        let mut ddl = Self {
            create,
            primary_key: None,
            indexes: Vec::new(),
        };
        for row in &indexes {
            let sql = match row.get::<_, Option<String>>(1) {
                Some(kind) => {
                    let sql = format!(
                        "ALTER TABLE {} ADD CONSTRAINT {} {}",
                        table.quoted(),
                        quote_ident(row.get(2)),
                        row.get::<_, String>(3)
                    );
                    if kind == "p" {
                        ddl.primary_key = Some(sql);
                        continue;
                    }
                    sql
                }
                None => row.get(0),
            };
            ddl.indexes.push(sql);
        }
        Ok(ddl)
    }

    /// The statements run before copying.
    pub fn before_copy(&self) -> impl Iterator<Item = &str> {
        std::iter::once(self.create.as_str()).chain(self.primary_key.as_deref())
    }
}
