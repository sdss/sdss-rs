//! Table row counts.

use std::fmt;
use std::time::Duration;

use postgres::Client;
use postgres::error::SqlState;

use crate::TableName;

/// Strategy used to count the rows of a table.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[cfg_attr(feature = "clap", derive(clap::ValueEnum))]
pub enum CountMode {
    /// `SELECT count(*)`, falling back to the estimate if it times out.
    #[default]
    Exact,
    /// Planner estimate from `pg_class.reltuples`. Fast but approximate.
    Estimate,
}

/// A number of rows, exact or estimated.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RowCount {
    pub value: i64,
    pub estimated: bool,
}

impl RowCount {
    pub fn exact(value: i64) -> Self {
        Self {
            value,
            estimated: false,
        }
    }

    pub fn estimated(value: i64) -> Self {
        Self {
            value,
            estimated: true,
        }
    }
}

/// With thousands separators, prefixed with `~` if estimated.
impl fmt::Display for RowCount {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let prefix = if self.estimated { "~" } else { "" };
        write!(f, "{prefix}{}", crate::fmt::thousands(self.value))
    }
}

/// Outcome of counting the rows of a table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CountResult {
    Rows(RowCount),
    /// The table does not exist.
    Missing,
    /// The count failed or no estimate is available.
    Unavailable,
}

impl CountResult {
    pub fn rows(&self) -> Option<RowCount> {
        match self {
            Self::Rows(count) => Some(*count),
            _ => None,
        }
    }
}

/// Counts the rows of each table, in order, with a single connection.
///
/// In [`CountMode::Exact`] each count is limited to `timeout`, after which the estimate
/// is used. Errors are logged and reported as [`CountResult::Unavailable`].
pub fn count_rows(
    client: &mut Client,
    tables: &[TableName],
    mode: CountMode,
    timeout: Duration,
) -> Vec<CountResult> {
    if mode == CountMode::Exact
        && let Err(err) = set_statement_timeout(client, Some(timeout))
    {
        log::warn!("Failed to set statement_timeout: {err}");
    }

    let counts = tables
        .iter()
        .map(|table| {
            let result = match mode {
                CountMode::Exact => exact_count(client, table),
                CountMode::Estimate => estimate_count(client, table),
            };
            result.unwrap_or_else(|err| {
                log::warn!("Failed to count rows of {table}: {err}");
                CountResult::Unavailable
            })
        })
        .collect();

    if mode == CountMode::Exact
        && let Err(err) = set_statement_timeout(client, None)
    {
        log::warn!("Failed to reset statement_timeout: {err}");
    }
    counts
}

/// Sets the session's `statement_timeout`, or resets it to the default with `None`.
pub fn set_statement_timeout(
    client: &mut Client,
    timeout: Option<Duration>,
) -> Result<(), postgres::Error> {
    match timeout {
        Some(timeout) => client.batch_execute(&format!(
            "SET statement_timeout = {}",
            timeout.as_millis()
        )),
        None => client.batch_execute("RESET statement_timeout"),
    }
}

/// Counts the rows with `SELECT count(*)`. If the query is cancelled, for example by
/// `statement_timeout`, returns the estimate instead.
pub fn exact_count(client: &mut Client, table: &TableName) -> Result<CountResult, postgres::Error> {
    let query = format!("SELECT count(*) FROM {}", table.quoted());
    match client.query_one(&query, &[]) {
        Ok(row) => Ok(CountResult::Rows(RowCount::exact(row.get(0)))),
        Err(err) if err.code() == Some(&SqlState::UNDEFINED_TABLE) => Ok(CountResult::Missing),
        Err(err) if err.code() == Some(&SqlState::QUERY_CANCELED) => {
            log::debug!("Count of {table} was cancelled; using the estimate.");
            estimate_count(client, table)
        }
        Err(err) => Err(err),
    }
}

/// Planner estimate of the number of rows (`pg_class.reltuples`). Unavailable for
/// tables that have never been vacuumed or analysed.
pub fn estimate_count(
    client: &mut Client,
    table: &TableName,
) -> Result<CountResult, postgres::Error> {
    let row = client.query_opt(
        "SELECT c.reltuples::bigint
         FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
         WHERE n.nspname = $1 AND c.relname = $2",
        &[&table.schema, &table.name],
    )?;
    Ok(match row {
        None => CountResult::Missing,
        Some(row) => match row.get::<_, i64>(0) {
            value if value >= 0 => CountResult::Rows(RowCount::estimated(value)),
            _ => CountResult::Unavailable,
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display() {
        assert_eq!(RowCount::exact(1234).to_string(), "1,234");
        assert_eq!(RowCount::estimated(1234).to_string(), "~1,234");
    }
}
