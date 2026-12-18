//! Disabling autovacuum on the destination tables during the copy, and restoring it.

use std::sync::Mutex;

use anyhow::Context;
use sdss_db::postgres::Client;
use sdss_db::{Server, TableName};

use crate::relations::{option_value, relations};

const OPTION: &str = "autovacuum_enabled";

/// Statements that restore autovacuum on the tables where it is currently disabled, for
/// the signal handler (see [`crate::interrupt`]).
static PENDING_RESTORE: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// The restore statements not yet run.
pub fn pending_restore() -> Vec<String> {
    PENDING_RESTORE
        .lock()
        .map(|pending| pending.clone())
        .unwrap_or_default()
}

fn set_pending(statements: Vec<String>) {
    if let Ok(mut pending) = PENDING_RESTORE.lock() {
        *pending = statements;
    }
}

/// The `autovacuum_enabled` setting of a table and its TOAST table before the copy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Saved {
    pub table: TableName,
    /// The value, or `None` if not set (autovacuum follows the server setting).
    pub heap: Option<String>,
    /// The same for the TOAST table, or `None` if the table has none.
    pub toast: Option<Option<String>>,
}

impl Saved {
    /// Disables autovacuum on the table and its TOAST table.
    pub fn disable_sql(&self) -> String {
        let toast = if self.toast.is_some() {
            format!(", toast.{OPTION} = false")
        } else {
            String::new()
        };
        format!(
            "ALTER TABLE {} SET ({OPTION} = false{toast})",
            self.table.quoted()
        )
    }

    /// Restores the original setting: the saved value, or the default if unset.
    pub fn restore_sql(&self) -> String {
        let action = |name: &str, value: &Option<String>| match value {
            Some(value) => format!("SET ({name} = {value})"),
            None => format!("RESET ({name})"),
        };
        let mut actions = vec![action(OPTION, &self.heap)];
        if let Some(toast) = &self.toast {
            actions.push(action(&format!("toast.{OPTION}"), toast));
        }
        format!(
            "ALTER TABLE {} {}",
            self.table.quoted(),
            actions.join(", ")
        )
    }
}

/// Keeps autovacuum disabled on a set of tables until [`Guard::restore`] is called or it
/// is dropped.
pub struct Guard<'a> {
    destination: &'a Server,
    disabled: Vec<Saved>,
}

impl<'a> Guard<'a> {
    /// Saves the current setting of the tables and disables autovacuum on them. If it
    /// fails, the tables already changed are restored.
    pub fn disable(
        destination: &'a Server,
        client: &mut Client,
        tables: &[TableName],
    ) -> anyhow::Result<Self> {
        let current = relations(client, tables).context("failed to read the table options")?;
        let mut guard = Self {
            destination,
            disabled: Vec::new(),
        };
        for table in tables {
            let relation = current
                .get(table)
                .with_context(|| format!("{table} does not exist on the destination"))?;
            let saved = Saved {
                table: table.clone(),
                heap: option_value(&relation.options, OPTION).map(str::to_owned),
                toast: relation
                    .toast_options
                    .as_ref()
                    .map(|options| option_value(options, OPTION).map(str::to_owned)),
            };
            let sql = saved.disable_sql();
            log::debug!("destination: {sql}");
            client
                .batch_execute(&sql)
                .with_context(|| format!("failed to disable autovacuum on {table}"))?;
            guard.disabled.push(saved);
            guard.update_pending();
        }
        log::info!(
            "Autovacuum disabled on {} table(s) on the destination.",
            guard.disabled.len()
        );
        Ok(guard)
    }

    fn update_pending(&self) {
        set_pending(self.disabled.iter().map(Saved::restore_sql).collect());
    }

    /// Restores the original settings, with a new connection (the ones used for the
    /// copy may be broken). Tables that can't be restored are reported with the
    /// statement that restores them.
    pub fn restore(mut self) -> anyhow::Result<()> {
        self.restore_all()
    }

    fn restore_all(&mut self) -> anyhow::Result<()> {
        if self.disabled.is_empty() {
            return Ok(());
        }
        let mut client = match self.destination.connect() {
            Ok(client) => client,
            Err(err) => {
                self.report_unrestored();
                return Err(err.context("failed to connect to restore autovacuum"));
            }
        };
        let mut failed = Vec::new();
        for saved in std::mem::take(&mut self.disabled) {
            let sql = saved.restore_sql();
            log::debug!("destination: {sql}");
            if let Err(err) = client.batch_execute(&sql) {
                log::error!(
                    "{}: failed to restore autovacuum: {err}",
                    saved.table
                );
                failed.push(saved);
            }
        }
        self.disabled = failed;
        self.update_pending();
        if self.disabled.is_empty() {
            log::info!("Autovacuum restored to its original settings.");
            Ok(())
        } else {
            self.report_unrestored();
            anyhow::bail!(
                "failed to restore autovacuum on {} table(s)",
                self.disabled.len()
            )
        }
    }

    /// Logs the statements that restore the tables still disabled, and forgets them.
    fn report_unrestored(&mut self) {
        log::error!(
            "Autovacuum is still disabled on some tables. Restore it on the destination with:"
        );
        for saved in self.disabled.drain(..) {
            log::error!("{};", saved.restore_sql());
        }
        set_pending(Vec::new());
    }
}

impl Drop for Guard<'_> {
    fn drop(&mut self) {
        if let Err(err) = self.restore_all() {
            log::error!("{err:#}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn statements() {
        let saved = Saved {
            table: TableName::new("catalogdb", "gaia_dr3_source"),
            heap: None,
            toast: Some(Some("true".into())),
        };
        assert_eq!(
            saved.disable_sql(),
            "ALTER TABLE \"catalogdb\".\"gaia_dr3_source\" \
             SET (autovacuum_enabled = false, toast.autovacuum_enabled = false)"
        );
        assert_eq!(
            saved.restore_sql(),
            "ALTER TABLE \"catalogdb\".\"gaia_dr3_source\" \
             RESET (autovacuum_enabled), SET (toast.autovacuum_enabled = true)"
        );

        let saved = Saved {
            heap: Some("false".into()),
            toast: None,
            ..saved
        };
        assert_eq!(
            saved.disable_sql(),
            "ALTER TABLE \"catalogdb\".\"gaia_dr3_source\" SET (autovacuum_enabled = false)"
        );
        assert_eq!(
            saved.restore_sql(),
            "ALTER TABLE \"catalogdb\".\"gaia_dr3_source\" SET (autovacuum_enabled = false)"
        );
    }
}
