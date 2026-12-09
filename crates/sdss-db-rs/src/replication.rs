//! Queries for PostgreSQL logical replication.
//!
//! Functions are grouped by the side they run on: the subscriber (the database that
//! receives the data) or the publisher (the one that sends it). They only read catalogue
//! tables and statistics views that regular users can access.

use std::collections::BTreeMap;
use std::fmt;

use postgres::Client;

use crate::TableName;

/// A subscription in the current database, with the state of its apply worker.
#[derive(Debug, Clone)]
pub struct Subscription {
    pub name: String,
    pub oid: u32,
    pub enabled: bool,
    /// Name of the replication slot on the publisher.
    pub slot: Option<String>,
    pub publications: Vec<String>,
    /// Whether the apply worker is running.
    pub connected: bool,
    /// Seconds since the apply worker last received a message (data or keepalive).
    pub seconds_since_message: Option<f64>,
}

/// Synchronisation state of a table in a subscription (`pg_subscription_rel.srsubstate`).
/// The normal progression is `Init` → `DataCopy` → `FinishedCopy` → `Synchronized` →
/// `Ready`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SyncState {
    /// `i`: waiting for a sync worker.
    Init,
    /// `d`: copying the existing rows.
    DataCopy,
    /// `f`: copy finished, catching up with changes made during it.
    FinishedCopy,
    /// `s`: caught up, being handed to the apply worker.
    Synchronized,
    /// `r`: normal replication.
    Ready,
    /// A code not known to this library.
    Unknown(String),
}

impl SyncState {
    pub fn from_code(code: &str) -> Self {
        match code {
            "i" => Self::Init,
            "d" => Self::DataCopy,
            "f" => Self::FinishedCopy,
            "s" => Self::Synchronized,
            "r" => Self::Ready,
            other => Self::Unknown(other.to_owned()),
        }
    }

    pub fn is_ready(&self) -> bool {
        *self == Self::Ready
    }
}

impl fmt::Display for SyncState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Init => f.write_str("Initializing"),
            Self::DataCopy => f.write_str("Copying initial data"),
            Self::FinishedCopy => f.write_str("Initial copy finished"),
            Self::Synchronized => f.write_str("Synchronizing"),
            Self::Ready => f.write_str("Ready"),
            Self::Unknown(code) => write!(f, "Unknown state '{code}'"),
        }
    }
}

/// Error counters of a subscription since its statistics were last reset.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ErrorStats {
    pub apply_errors: i64,
    pub sync_errors: i64,
}

// --- Subscriber side ---------------------------------------------------------------

/// Subscriptions in the current database, ordered by name. If `only` is not empty, only
/// those subscriptions are returned.
///
/// `pg_subscription.subconninfo` is not readable by regular users, so the publisher's
/// connection string is not available.
pub fn subscriptions(
    client: &mut Client,
    only: &[String],
) -> Result<Vec<Subscription>, postgres::Error> {
    // The apply worker is the pg_stat_subscription row with relid NULL.
    let rows = client.query(
        "SELECT s.subname::text, s.oid, s.subenabled, s.subslotname::text,
                s.subpublications, w.pid IS NOT NULL AS connected,
                EXTRACT(EPOCH FROM now() - w.last_msg_receipt_time)::float8
         FROM pg_subscription s
         LEFT JOIN LATERAL (
             SELECT pid, last_msg_receipt_time FROM pg_stat_subscription
             WHERE subid = s.oid AND relid IS NULL
             ORDER BY last_msg_receipt_time DESC NULLS LAST LIMIT 1
         ) w ON true
         WHERE s.subdbid = (SELECT oid FROM pg_database WHERE datname = current_database())
           AND (cardinality($1::text[]) = 0 OR s.subname = ANY($1))
         ORDER BY s.subname",
        &[&only],
    )?;

    Ok(rows
        .iter()
        .map(|row| Subscription {
            name: row.get(0),
            oid: row.get(1),
            enabled: row.get(2),
            slot: row.get(3),
            publications: row.get(4),
            connected: row.get(5),
            seconds_since_message: row.get(6),
        })
        .collect())
}

/// Tables of a subscription and their synchronisation state.
pub fn subscription_tables(
    client: &mut Client,
    subscription_oid: u32,
) -> Result<Vec<(TableName, SyncState)>, postgres::Error> {
    let rows = client.query(
        "SELECT n.nspname::text, c.relname::text, sr.srsubstate::text
         FROM pg_subscription_rel sr
         JOIN pg_class c ON c.oid = sr.srrelid
         JOIN pg_namespace n ON n.oid = c.relnamespace
         WHERE sr.srsubid = $1",
        &[&subscription_oid],
    )?;
    Ok(rows
        .iter()
        .map(|row| {
            let table = TableName::new(row.get::<_, String>(0), row.get::<_, String>(1));
            (table, SyncState::from_code(row.get(2)))
        })
        .collect())
}

/// Error counters by subscription OID (`pg_stat_subscription_stats`). Fails on
/// PostgreSQL < 15, where the view does not exist.
pub fn error_stats(client: &mut Client) -> Result<BTreeMap<u32, ErrorStats>, postgres::Error> {
    let rows = client.query(
        "SELECT subid, apply_error_count, sync_error_count FROM pg_stat_subscription_stats",
        &[],
    )?;
    Ok(rows
        .iter()
        .map(|row| {
            let stats = ErrorStats {
                apply_errors: row.get(1),
                sync_errors: row.get(2),
            };
            (row.get(0), stats)
        })
        .collect())
}

/// Rows processed so far by the `COPY` commands running in this server, such as the
/// initial copy of subscribed tables (`pg_stat_progress_copy`, PostgreSQL 14+).
pub fn copy_progress(client: &mut Client) -> Result<BTreeMap<TableName, i64>, postgres::Error> {
    let rows = client.query(
        "SELECT n.nspname::text, c.relname::text, p.tuples_processed
         FROM pg_stat_progress_copy p
         JOIN pg_class c ON c.oid = p.relid
         JOIN pg_namespace n ON n.oid = c.relnamespace",
        &[],
    )?;
    Ok(rows
        .iter()
        .map(|row| {
            let table = TableName::new(row.get::<_, String>(0), row.get::<_, String>(1));
            (table, row.get(2))
        })
        .collect())
}

// --- Publisher side ----------------------------------------------------------------

/// Tables included in any of the given publications.
pub fn published_tables(
    client: &mut Client,
    publications: &[String],
) -> Result<Vec<TableName>, postgres::Error> {
    let rows = client.query(
        "SELECT DISTINCT schemaname::text, tablename::text
         FROM pg_publication_tables WHERE pubname = ANY($1)",
        &[&publications],
    )?;
    Ok(rows
        .iter()
        .map(|row| TableName::new(row.get::<_, String>(0), row.get::<_, String>(1)))
        .collect())
}

/// Availability of the WAL a replication slot needs (`pg_replication_slots.wal_status`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WalStatus {
    /// Within `max_wal_size`.
    Reserved,
    /// Beyond `max_wal_size`, but still kept for the slot.
    Extended,
    /// Some required WAL will be removed at the next checkpoint. The slot can still
    /// recover if its consumer catches up first.
    Unreserved,
    /// Required WAL has been removed. The slot is unusable.
    Lost,
    Unknown(String),
}

impl WalStatus {
    pub fn from_code(code: &str) -> Self {
        match code {
            "reserved" => Self::Reserved,
            "extended" => Self::Extended,
            "unreserved" => Self::Unreserved,
            "lost" => Self::Lost,
            other => Self::Unknown(other.to_owned()),
        }
    }
}

impl fmt::Display for WalStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Reserved => "reserved",
            Self::Extended => "extended",
            Self::Unreserved => "unreserved",
            Self::Lost => "lost",
            Self::Unknown(code) => code,
        })
    }
}

/// State of a replication slot on the publisher.
#[derive(Debug, Clone, PartialEq)]
pub struct SlotStatus {
    /// Whether a consumer (walsender) is using the slot.
    pub active: bool,
    pub wal_status: Option<WalStatus>,
    /// Bytes of WAL the consumer has not yet confirmed.
    pub lag_bytes: Option<f64>,
    /// Time between a change being flushed on the publisher and its consumer confirming
    /// it was applied (`pg_stat_replication.replay_lag`). `None` while idle, or for roles
    /// without the privileges of `pg_read_all_stats`.
    pub replay_lag_seconds: Option<f64>,
}

/// State of a replication slot. `None` if the slot does not exist.
pub fn slot_status(client: &mut Client, slot: &str) -> Result<Option<SlotStatus>, postgres::Error> {
    let row = client.query_opt(
        "SELECT s.active, s.wal_status,
                pg_wal_lsn_diff(pg_current_wal_lsn(), s.confirmed_flush_lsn)::float8,
                EXTRACT(EPOCH FROM r.replay_lag)::float8
         FROM pg_replication_slots s
         LEFT JOIN pg_stat_replication r ON r.pid = s.active_pid
         WHERE s.slot_name = $1",
        &[&slot],
    )?;
    Ok(row.map(|row| SlotStatus {
        active: row.get(0),
        wal_status: row.get::<_, Option<&str>>(1).map(WalStatus::from_code),
        lag_bytes: row.get(2),
        replay_lag_seconds: row.get(3),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sync_states() {
        assert!(SyncState::from_code("r").is_ready());
        assert_eq!(SyncState::from_code("d"), SyncState::DataCopy);
        assert_eq!(
            SyncState::from_code("x").to_string(),
            "Unknown state 'x'"
        );
        assert_eq!(WalStatus::from_code("lost"), WalStatus::Lost);
        assert_eq!(WalStatus::from_code("lost").to_string(), "lost");
    }
}
