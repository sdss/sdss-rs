//! Collection of the replication status of a flow (publisher → subscriber).
//!
//! The subscriber (target) is the source of truth for which tables are replicated and
//! their synchronisation state (`pg_subscription_rel`). The publisher (source) provides
//! the list of published tables, to detect tables missing from the subscription, and the
//! replication slot lag. Row counts are obtained from both sides.

use std::collections::{BTreeMap, BTreeSet};
use std::thread;
use std::time::Duration;

use anyhow::Context;
use sdss_db::catalog::{ColumnDiff, table_columns};
use sdss_db::count::{CountMode, CountResult, RowCount, count_rows};
use sdss_db::replication::{self, SlotStatus, SyncState, WalStatus};
use sdss_db::{Server, TableName};
use serde::Serialize;

use crate::state::{ErrorCounts, Mismatch, State, flow_prefix, subscription_key};

/// Options that affect how the status is collected.
#[derive(Debug, Clone)]
pub struct Options {
    /// Only consider these subscriptions. Empty means all.
    pub subscriptions: Vec<String>,
    pub row_counts: CountMode,
    pub count_timeout: Duration,
    /// Consecutive checks with differing row counts after which a synced table is
    /// reported as an error.
    pub mismatch_checks: u32,
    /// Time of this check (RFC 3339), recorded in the state.
    pub now: String,
}

/// Replication state of a single table, as shown in the dashboard.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Synced,
    InProgress,
    Error,
}

impl Status {
    fn label(self) -> &'static str {
        match self {
            Self::Synced => "Synced",
            Self::InProgress => "In progress",
            Self::Error => "Error",
        }
    }
}

/// Count of tables by status.
#[derive(Debug, Default, Clone, Copy, Serialize)]
pub struct Totals {
    pub tables: usize,
    pub synced: usize,
    pub in_progress: usize,
    pub error: usize,
}

impl Totals {
    fn add(&mut self, status: Status) {
        self.tables += 1;
        match status {
            Status::Synced => self.synced += 1,
            Status::InProgress => self.in_progress += 1,
            Status::Error => self.error += 1,
        }
    }

    pub fn merge(&mut self, other: &Totals) {
        self.tables += other.tables;
        self.synced += other.synced;
        self.in_progress += other.in_progress;
        self.error += other.error;
    }

    /// E.g. `3 tables · 2 synced · 1 error`.
    fn summary(&self) -> String {
        let mut parts = vec![format!(
            "{} table{}",
            self.tables,
            if self.tables == 1 { "" } else { "s" }
        )];
        for (n, status) in [
            (self.synced, Status::Synced),
            (self.in_progress, Status::InProgress),
            (self.error, Status::Error),
        ] {
            if n > 0 {
                parts.push(format!("{n} {}", status.label().to_lowercase()));
            }
        }
        parts.join(" · ")
    }
}

#[derive(Debug, Serialize)]
pub struct FlowReport {
    pub title: String,
    /// Short name of the source and target servers, used in column headers.
    pub source: String,
    pub target: String,
    /// `host/dbname` of the source and target servers.
    pub source_server: Option<String>,
    pub target_server: Option<String>,
    pub subscriptions: Vec<SubscriptionReport>,
    pub schemas: Vec<SchemaReport>,
    pub totals: Totals,
    /// Problems that prevented collecting (part of) the status, or that break replication.
    pub errors: Vec<String>,
    /// Problems that may break replication soon.
    pub warnings: Vec<String>,
}

impl FlowReport {
    /// A flow that is not monitored yet.
    pub fn placeholder(title: &str) -> Self {
        Self {
            title: title.to_owned(),
            source: String::new(),
            target: String::new(),
            source_server: None,
            target_server: None,
            subscriptions: Vec::new(),
            schemas: Vec::new(),
            totals: Totals::default(),
            errors: Vec::new(),
            warnings: Vec::new(),
        }
    }
}

#[derive(Debug, Serialize)]
pub struct SubscriptionReport {
    pub name: String,
    pub enabled: bool,
    pub connected: bool,
    pub publications: Vec<String>,
    pub lag: String,
    /// Replication slot problem shown on the subscription line, e.g. `slot lost`.
    pub slot_problem: Option<String>,
    /// `warning` or `error`, for `slot_problem`.
    pub slot_level: Option<&'static str>,
    /// Apply and initial sync errors since the statistics were last reset
    /// (`pg_stat_subscription_stats`, PostgreSQL 15+). `None` if unavailable.
    pub apply_errors: Option<i64>,
    pub sync_errors: Option<i64>,
    /// Increase of the error counters since the previous run.
    pub new_apply_errors: i64,
    pub new_sync_errors: i64,
}

#[derive(Debug, Serialize)]
pub struct SchemaReport {
    pub name: String,
    pub summary: String,
    pub tables: Vec<TableReport>,
}

#[derive(Debug, Serialize)]
pub struct TableReport {
    pub name: String,
    pub source_rows: String,
    pub target_rows: String,
    pub difference: String,
    pub status: Status,
    pub status_label: &'static str,
    pub note: Option<String>,
}

/// Collects the status of the replication from `source` to `target`. Never fails: errors
/// are recorded in the returned report.
pub fn collect_flow(
    title: &str,
    source: &Server,
    target: &Server,
    opts: &Options,
    state: &mut State,
) -> FlowReport {
    let mut report = FlowReport::placeholder(title);
    report.source = source.name.clone();
    report.target = target.name.clone();
    report.source_server = Some(format!("{}/{}", source.host(), source.dbname()));
    report.target_server = Some(format!("{}/{}", target.host(), target.dbname()));

    match collect_into(&mut report, source, target, opts, state) {
        // Only forget tables that are gone if we actually saw the full list.
        Ok(()) => state.prune(&flow_prefix(&source.name, &target.name)),
        Err(err) => {
            log::error!("{title}: {err:#}");
            report.errors.push(format!("{err:#}"));
        }
    }
    report
}

/// What we know about a replicated table before counting rows.
#[derive(Default)]
struct TableInfo {
    /// `pg_subscription_rel.srsubstate`, if the table is part of a subscription.
    substate: Option<SyncState>,
    published: bool,
    /// Rows copied so far, if an initial copy is running (`pg_stat_progress_copy`).
    copied_rows: Option<i64>,
    /// Column differences, if the table exists on both servers and both were read.
    columns: Option<ColumnDiff>,
}

fn collect_into(
    report: &mut FlowReport,
    source: &Server,
    target: &Server,
    opts: &Options,
    state: &mut State,
) -> anyhow::Result<()> {
    let mut target_client = target.connect()?;
    let subscriptions = replication::subscriptions(&mut target_client, &opts.subscriptions)
        .with_context(|| format!("failed to read subscriptions on {target}"))?;

    for name in &opts.subscriptions {
        if !subscriptions.iter().any(|s| &s.name == name) {
            report.errors.push(format!(
                "Subscription {name} not found on {target}."
            ));
        }
    }
    if subscriptions.is_empty() {
        log::info!(
            "{}: no subscriptions found on {target}.",
            report.title
        );
        return Ok(());
    }

    let error_stats = replication::error_stats(&mut target_client).unwrap_or_else(|err| {
        log::debug!("pg_stat_subscription_stats unavailable: {err:#}");
        BTreeMap::new()
    });
    let copy_progress = replication::copy_progress(&mut target_client).unwrap_or_else(|err| {
        log::debug!("pg_stat_progress_copy unavailable: {err:#}");
        BTreeMap::new()
    });

    let mut tables: BTreeMap<TableName, TableInfo> = BTreeMap::new();
    for sub in &subscriptions {
        for (key, state) in replication::subscription_tables(&mut target_client, sub.oid)
            .with_context(|| {
                format!(
                    "failed to read tables of subscription {}",
                    sub.name
                )
            })?
        {
            let copied_rows = copy_progress.get(&key).copied();
            let info = tables.entry(key).or_default();
            info.substate = Some(state);
            info.copied_rows = copied_rows;
        }
    }

    // The source is optional: without it we can still report the subscriber state.
    let publications: BTreeSet<String> = subscriptions
        .iter()
        .flat_map(|s| s.publications.iter().cloned())
        .collect();
    let mut source_client = match source.connect() {
        Ok(client) => Some(client),
        Err(err) => {
            log::error!("{}: {err:#}", report.title);
            report.errors.push(format!(
                "{err:#}. Row counts on {} and publication checks are unavailable.",
                source.name
            ));
            None
        }
    };

    // Slot name -> status (None if the slot does not exist).
    let mut slots: BTreeMap<String, Option<SlotStatus>> = BTreeMap::new();
    if let Some(client) = source_client.as_mut() {
        let publications: Vec<String> = publications.into_iter().collect();
        match replication::published_tables(client, &publications) {
            Ok(published) => {
                for key in published {
                    tables.entry(key).or_default().published = true;
                }
            }
            Err(err) => report.errors.push(format!(
                "Failed to read publications on {source}: {err:#}"
            )),
        }
        for slot in subscriptions.iter().filter_map(|s| s.slot.as_deref()) {
            match replication::slot_status(client, slot) {
                Ok(status) => {
                    slots.insert(slot.to_owned(), status);
                }
                Err(err) => log::warn!("Failed to read status of slot {slot}: {err:#}"),
            }
        }
    }

    report.subscriptions = subscriptions
        .iter()
        .map(|sub| {
            let stats = error_stats.get(&sub.oid);
            let key = subscription_key(
                &flow_prefix(&source.name, &target.name),
                &sub.name,
            );
            let new = match stats {
                Some(stats) => state.observe_errors(
                    &key,
                    ErrorCounts {
                        apply: stats.apply_errors,
                        sync: stats.sync_errors,
                    },
                ),
                None => {
                    state.keep(&key);
                    ErrorCounts::default()
                }
            };
            // Outer None: slot unknown (no source or query failed). Inner: not found.
            let slot = sub.slot.as_ref().and_then(|slot| slots.get(slot));
            let status = slot.and_then(Option::as_ref);
            let (slot_problem, slot_level) = match slot {
                Some(None) => (Some("slot missing".to_owned()), Some("error")),
                Some(Some(status)) => match &status.wal_status {
                    Some(WalStatus::Lost) => (Some("slot lost".to_owned()), Some("error")),
                    Some(WalStatus::Unreserved) => (
                        Some("slot unreserved".to_owned()),
                        Some("warning"),
                    ),
                    Some(WalStatus::Extended) => {
                        (Some("slot extended".to_owned()), Some("warning"))
                    }
                    _ => (None, None),
                },
                None => (None, None),
            };
            SubscriptionReport {
                name: sub.name.clone(),
                enabled: sub.enabled,
                connected: sub.connected,
                publications: sub.publications.clone(),
                lag: format_lag(
                    status.and_then(|s| s.replay_lag_seconds),
                    status.and_then(|s| s.lag_bytes),
                    sub.seconds_since_message,
                ),
                slot_problem,
                slot_level,
                apply_errors: stats.map(|s| s.apply_errors),
                sync_errors: stats.map(|s| s.sync_errors),
                new_apply_errors: new.apply,
                new_sync_errors: new.sync,
            }
        })
        .collect();

    for sub in &subscriptions {
        let Some(slot_name) = &sub.slot else { continue };
        let (title, source_name) = (&report.title, &source.name);
        match slots.get(slot_name) {
            Some(None) => report.errors.push(format!(
                "Replication slot {slot_name} of subscription {} not found on {source_name}. \
                 Replication cannot resume until the slot is recreated.",
                sub.name
            )),
            Some(Some(status)) if status.wal_status == Some(WalStatus::Lost) => {
                report.errors.push(format!(
                    "Replication slot {slot_name} on {source_name} is lost: WAL it needed was \
                     removed (max_slot_wal_keep_size). Subscription {} must be recreated and \
                     the tables resynchronised.",
                    sub.name
                ))
            }
            Some(Some(status)) if status.wal_status == Some(WalStatus::Unreserved) => {
                report.warnings.push(format!(
                    "Replication slot {slot_name} on {source_name} is unreserved: it is close to \
                     max_slot_wal_keep_size and will be lost unless {} catches up.",
                    sub.name
                ))
            }
            _ => continue,
        }
        log::warn!("{title}: replication slot {slot_name} has problems.");
    }

    for sub in &report.subscriptions {
        let new_errors = [
            (sub.new_apply_errors, "apply"),
            (sub.new_sync_errors, "sync"),
        ]
        .into_iter()
        .filter(|(n, _)| *n > 0)
        .map(|(n, kind)| {
            format!(
                "{n} {kind} error{}",
                if n == 1 { "" } else { "s" }
            )
        })
        .collect::<Vec<_>>();
        if !new_errors.is_empty() {
            let message = format!(
                "Subscription {} reported {} since the last check. See the PostgreSQL log on {}.",
                sub.name,
                new_errors.join(" and "),
                target.name
            );
            log::warn!("{}: {message}", report.title);
            report.errors.push(message);
        }
    }

    let keys: Vec<TableName> = tables.keys().cloned().collect();

    // Compare column definitions. Schema changes are not replicated.
    if let Some(client) = source_client.as_mut() {
        match (
            table_columns(client, &keys),
            table_columns(&mut target_client, &keys),
        ) {
            (Ok(source_columns), Ok(target_columns)) => {
                for (table, info) in tables.iter_mut() {
                    if let (Some(s), Some(t)) = (
                        source_columns.get(table),
                        target_columns.get(table),
                    ) {
                        info.columns = Some(ColumnDiff::compare(s, t));
                    }
                }
            }
            (Err(err), _) | (_, Err(err)) => {
                log::warn!("Failed to read table columns: {err:#}");
            }
        }
    }

    // Count rows on both servers concurrently.
    log::info!(
        "{}: counting rows of {} tables.",
        report.title,
        keys.len()
    );
    let (mode, timeout) = (opts.row_counts, opts.count_timeout);
    let (source_counts, target_counts) = thread::scope(|scope| {
        let source_handle = source_client
            .as_mut()
            .map(|client| scope.spawn(|| count_rows(client, &keys, mode, timeout)));
        let target_counts = count_rows(&mut target_client, &keys, mode, timeout);
        let source_counts =
            source_handle.map(|handle| handle.join().expect("count thread panicked"));
        (source_counts, target_counts)
    });

    let mut schemas: BTreeMap<String, Vec<TableReport>> = BTreeMap::new();
    for (i, (table_name, info)) in tables.into_iter().enumerate() {
        let source_count = source_counts.as_ref().map(|counts| &counts[i]);
        let key = format!(
            "{}{table_name}",
            flow_prefix(&source.name, &target.name)
        );
        let TableName { schema, name } = table_name;
        let (mut table, difference) = build_table_row(
            name,
            &info,
            source_count,
            &target_counts[i],
            source_client.is_some(),
            &report.target,
        );
        let mismatch = state.observe(&key, difference, &opts.now);
        apply_mismatch(&mut table, mismatch, opts.mismatch_checks);
        report.totals.add(table.status);
        schemas.entry(schema).or_default().push(table);
    }

    report.schemas = schemas
        .into_iter()
        .map(|(name, tables)| {
            let mut totals = Totals::default();
            tables.iter().for_each(|t| totals.add(t.status));
            SchemaReport {
                name,
                summary: totals.summary(),
                tables,
            }
        })
        .collect();

    Ok(())
}

fn build_table_row(
    name: String,
    info: &TableInfo,
    source_count: Option<&CountResult>,
    target_count: &CountResult,
    source_available: bool,
    target_name: &str,
) -> (TableReport, Option<i64>) {
    let mut notes = Vec::new();

    let mut status = match &info.substate {
        Some(SyncState::Ready) => Status::Synced,
        Some(state) => {
            let mut note = state.to_string();
            if *state == SyncState::DataCopy
                && let Some(copied) = info.copied_rows
            {
                let copied = sdss_db::fmt::thousands(copied);
                note.push_str(&format!(" ({copied} rows so far)"));
            }
            notes.push(note);
            Status::InProgress
        }
        None => {
            notes.push("Published but not in the subscription (REFRESH PUBLICATION?)".to_owned());
            Status::Error
        }
    };

    if source_available && info.substate.is_some() && !info.published {
        notes.push("No longer in the publication".to_owned());
    }
    if let Some(diff) = &info.columns {
        // A missing column makes the apply worker fail as soon as a change arrives.
        if !diff.missing_on_target.is_empty() {
            notes.push(format!(
                "Columns missing on {target_name}: {}",
                diff.missing_on_target.join(", ")
            ));
            status = Status::Error;
        }
        if !diff.extra_on_target.is_empty() {
            notes.push(format!(
                "Extra columns on {target_name}: {}",
                diff.extra_on_target.join(", ")
            ));
        }
        if !diff.type_mismatches.is_empty() {
            let mismatches: Vec<String> = diff
                .type_mismatches
                .iter()
                .map(|(name, source, target)| format!("{name} ({source} vs {target})"))
                .collect();
            notes.push(format!(
                "Column types differ: {}",
                mismatches.join(", ")
            ));
        }
    }
    if matches!(source_count, Some(CountResult::Missing)) {
        notes.push("Missing on source".to_owned());
        status = Status::Error;
    }
    if matches!(target_count, CountResult::Missing) {
        notes.push(format!("Missing on {target_name}"));
        status = Status::Error;
    }

    let source_rows = source_count.and_then(CountResult::rows);
    let target_rows = target_count.rows();
    // Only exact counts of synced tables are compared; see apply_mismatch.
    let comparable = match (source_rows, target_rows) {
        (Some(s), Some(t)) if status == Status::Synced && !s.estimated && !t.estimated => {
            Some(t.value - s.value)
        }
        _ => None,
    };
    let difference = match (source_rows, target_rows) {
        (Some(s), Some(t)) => RowCount {
            value: t.value - s.value,
            estimated: s.estimated || t.estimated,
        }
        .to_string(),
        _ => "—".to_owned(),
    };
    if source_rows.is_some_and(|c| c.estimated) || target_rows.is_some_and(|c| c.estimated) {
        notes.push("~ estimated row count".to_owned());
    }

    let report = TableReport {
        name,
        source_rows: source_rows.map_or_else(|| "—".to_owned(), |c| c.to_string()),
        target_rows: target_rows.map_or_else(|| "—".to_owned(), |c| c.to_string()),
        difference,
        status,
        status_label: status.label(),
        note: (!notes.is_empty()).then(|| notes.join(" · ")),
    };
    (report, comparable)
}

/// Adds a note for a row count mismatch of a synced table, and marks the table as an
/// error once the mismatch has persisted for `threshold` consecutive checks.
fn apply_mismatch(table: &mut TableReport, mismatch: Option<&Mismatch>, threshold: u32) {
    let Some(mismatch) = mismatch else {
        return;
    };
    let note = if mismatch.checks >= threshold {
        table.status = Status::Error;
        table.status_label = Status::Error.label();
        let since = mismatch
            .first_seen
            .parse::<jiff::Timestamp>()
            .map(|t| t.strftime("%Y-%m-%d %H:%M UTC").to_string())
            .unwrap_or_else(|_| mismatch.first_seen.clone());
        format!(
            "Row counts differ in {} consecutive checks, since {since}",
            mismatch.checks
        )
    } else {
        format!(
            "Row counts differ ({} of {threshold} checks before error)",
            mismatch.checks
        )
    };
    table.note = Some(match table.note.take() {
        Some(existing) => format!("{note} · {existing}"),
        None => note,
    });
}

/// E.g. `<1 s (24 B) · last message 3 s ago`. The replay time is preferred; the WAL
/// bytes are shown in parentheses when both are known.
fn format_lag(
    replay_seconds: Option<f64>,
    bytes: Option<f64>,
    seconds_since_message: Option<f64>,
) -> String {
    let bytes = bytes.map(sdss_db::fmt::bytes);
    let lag = match (replay_seconds.map(sdss_db::fmt::seconds), bytes) {
        (Some(time), Some(bytes)) => Some(format!("{time} ({bytes})")),
        (time, bytes) => time.or(bytes),
    };
    let mut parts = Vec::new();
    parts.extend(lag);
    if let Some(seconds) = seconds_since_message {
        parts.push(format!(
            "last message {} ago",
            sdss_db::fmt::seconds(seconds)
        ));
    }
    if parts.is_empty() {
        "unknown".to_owned()
    } else {
        parts.join(" · ")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lag() {
        assert_eq!(format_lag(None, None, None), "unknown");
        assert_eq!(
            format_lag(Some(0.3), Some(24.0), Some(3.0)),
            "<1 s (24 B) · last message 3 s ago"
        );
        assert_eq!(format_lag(None, Some(2048.0), None), "2.0 kB");
    }

    #[test]
    fn totals_summary() {
        let mut totals = Totals::default();
        totals.add(Status::Synced);
        totals.add(Status::Synced);
        totals.add(Status::Error);
        assert_eq!(totals.summary(), "3 tables · 2 synced · 1 error");
    }

    fn rows(value: i64) -> CountResult {
        CountResult::Rows(RowCount::exact(value))
    }

    #[test]
    fn synced_table() {
        let info = TableInfo {
            substate: Some(SyncState::Ready),
            published: true,
            copied_rows: None,
            columns: None,
        };
        let (row, _) = build_table_row(
            "t".into(),
            &info,
            Some(&rows(10)),
            &rows(10),
            true,
            "pipelines",
        );
        assert_eq!(row.status, Status::Synced);
        assert_eq!(row.difference, "0");
        assert_eq!(row.note, None);
    }

    #[test]
    fn copying_table() {
        let info = TableInfo {
            substate: Some(SyncState::DataCopy),
            published: true,
            copied_rows: None,
            columns: None,
        };
        let (row, _) = build_table_row(
            "t".into(),
            &info,
            Some(&rows(1000)),
            &rows(10),
            true,
            "pipelines",
        );
        assert_eq!(row.status, Status::InProgress);
        assert_eq!(row.difference, "-990");
        assert_eq!(row.note.as_deref(), Some("Copying initial data"));
    }

    #[test]
    fn published_but_not_subscribed() {
        let info = TableInfo {
            substate: None,
            published: true,
            copied_rows: None,
            columns: None,
        };
        let (row, _) = build_table_row(
            "t".into(),
            &info,
            Some(&rows(5)),
            &CountResult::Missing,
            true,
            "pipelines",
        );
        assert_eq!(row.status, Status::Error);
        assert_eq!(row.target_rows, "—");
    }

    fn synced_row() -> TableReport {
        let info = TableInfo {
            substate: Some(SyncState::Ready),
            published: true,
            copied_rows: None,
            columns: None,
        };
        let (row, difference) = build_table_row(
            "t".into(),
            &info,
            Some(&rows(10)),
            &rows(12),
            true,
            "pipelines",
        );
        assert_eq!(difference, Some(2));
        row
    }

    #[test]
    fn transient_mismatch_is_a_note() {
        let mut row = synced_row();
        let mismatch = Mismatch {
            checks: 1,
            first_seen: "2026-12-08T01:00:00Z".into(),
            last_difference: 2,
        };
        apply_mismatch(&mut row, Some(&mismatch), 3);
        assert_eq!(row.status, Status::Synced);
        assert_eq!(
            row.note.as_deref(),
            Some("Row counts differ (1 of 3 checks before error)")
        );
    }

    #[test]
    fn persistent_mismatch_is_an_error() {
        let mut row = synced_row();
        let mismatch = Mismatch {
            checks: 3,
            first_seen: "2026-12-08T01:00:00Z".into(),
            last_difference: 2,
        };
        apply_mismatch(&mut row, Some(&mismatch), 3);
        assert_eq!(row.status, Status::Error);
        assert_eq!(row.status_label, "Error");
        assert_eq!(
            row.note.as_deref(),
            Some("Row counts differ in 3 consecutive checks, since 2026-12-08 01:00 UTC")
        );
    }

    #[test]
    fn in_progress_tables_are_not_compared() {
        let info = TableInfo {
            substate: Some(SyncState::DataCopy),
            published: true,
            copied_rows: None,
            columns: None,
        };
        let (_, difference) = build_table_row(
            "t".into(),
            &info,
            Some(&rows(10)),
            &rows(5),
            true,
            "pipelines",
        );
        assert_eq!(difference, None);
    }

    #[test]
    fn missing_column_is_an_error() {
        let info = TableInfo {
            substate: Some(SyncState::Ready),
            published: true,
            copied_rows: None,
            columns: Some(ColumnDiff {
                missing_on_target: vec!["new_col".into()],
                extra_on_target: vec![],
                type_mismatches: vec![("x".into(), "integer".into(), "bigint".into())],
            }),
        };
        let (row, _) = build_table_row(
            "t".into(),
            &info,
            Some(&rows(1)),
            &rows(1),
            true,
            "pipelines",
        );
        assert_eq!(row.status, Status::Error);
        assert_eq!(
            row.note.as_deref(),
            Some(
                "Columns missing on pipelines: new_col · Column types differ: x (integer vs bigint)"
            )
        );
    }
}
