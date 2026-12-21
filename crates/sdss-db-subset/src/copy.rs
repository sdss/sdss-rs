//! Streams a table subset from the source to the destination.

use std::io::{self, Read};
use std::time::{Duration, Instant};

use anyhow::Context;
use sdss_db::postgres::Client;

use crate::chunks::CatalogidRange;
use crate::plan::Plan;

/// How often the progress of a copy is logged.
const PROGRESS_INTERVAL: Duration = Duration::from_secs(60);

/// Outcome of copying one table or chunk.
#[derive(Debug, Clone, Copy, Default)]
pub struct Stats {
    /// Rows in the subset, copied to the temporary table.
    pub copied: u64,
    /// Rows inserted into the final table: those not already there.
    pub inserted: u64,
    /// Rows not in the final table by key that were not inserted either, because they
    /// conflict with a unique constraint of the final table (see [`Plan::insert_sql`]).
    pub conflicts: u64,
    pub bytes: u64,
    pub elapsed: Duration,
}

impl std::ops::AddAssign for Stats {
    fn add_assign(&mut self, other: Self) {
        self.copied += other.copied;
        self.inserted += other.inserted;
        self.conflicts += other.conflicts;
        self.bytes += other.bytes;
        self.elapsed += other.elapsed;
    }
}

/// Copies the subset of a table, one catalogid range at a time (see [`copy_chunk`]).
/// `label` identifies the table in the log messages.
///
/// Each chunk is committed on its own, so if a chunk fails the previous ones are kept
/// and a new run skips their rows when inserting. With `progress`, the chunks recorded
/// there are skipped, and each chunk is recorded once committed.
pub fn copy_table(
    source: &mut Client,
    destination: &mut Client,
    plan: &Plan,
    ranges: &[CatalogidRange],
    work_mem: Option<&str>,
    mut progress: Option<&mut crate::progress::Progress>,
    label: &str,
) -> anyhow::Result<Stats> {
    let mut total = Stats::default();
    for (i, range) in ranges.iter().enumerate() {
        crate::interrupt::check()?;
        if progress
            .as_deref()
            .is_some_and(|progress| progress.is_done(&plan.table, range))
        {
            log::debug!("{label}: {range} already copied; skipped.");
            continue;
        }
        let label = if ranges.len() > 1 {
            format!("{label}: chunk {}/{}", i + 1, ranges.len())
        } else {
            label.to_owned()
        };
        log::debug!("{label}: copying {range}.");
        let stats = copy_chunk(source, destination, plan, range, work_mem, &label)
            .with_context(|| format!("chunk {}/{} ({range})", i + 1, ranges.len()))?;
        if let Some(progress) = progress.as_deref_mut() {
            progress.record(&plan.table, range, &stats)?;
        }
        if ranges.len() > 1 {
            log::info!("{label}: {}.", stats.summary());
        }
        total += stats;
    }
    Ok(total)
}

impl Stats {
    /// A one-line summary, e.g. `1,000 rows, 800 new (1.2 MB in 3.4 s)`, with the rows
    /// skipped because of a conflict, if any (`1,000 rows, 800 new, 5 conflicting ...`).
    pub fn summary(&self) -> String {
        let conflicts = if self.conflicts > 0 {
            format!(
                ", {} conflicting",
                sdss_db::fmt::thousands(self.conflicts as i64)
            )
        } else {
            String::new()
        };
        format!(
            "{} rows, {} new{conflicts} ({} in {})",
            sdss_db::fmt::thousands(self.copied as i64),
            sdss_db::fmt::thousands(self.inserted as i64),
            sdss_db::fmt::bytes(self.bytes as f64),
            sdss_db::fmt::seconds(self.elapsed.as_secs_f64())
        )
    }
}

/// Copies the rows of a table for a range of catalogids, in a single transaction on the
/// destination: streams them with `COPY` into a temporary table, then inserts the rows
/// that are not already in the final table. Nothing is changed on the destination if any
/// step fails.
fn copy_chunk(
    source: &mut Client,
    destination: &mut Client,
    plan: &Plan,
    range: &CatalogidRange,
    work_mem: Option<&str>,
    label: &str,
) -> anyhow::Result<Stats> {
    let start = Instant::now();
    let mut tx = destination.transaction()?;

    if let Some(work_mem) = work_mem {
        tx.batch_execute(&format!(
            "SET LOCAL work_mem = '{}'",
            work_mem.replace('\'', "''")
        ))
        .context("failed to set work_mem")?;
    }

    let sql = plan.create_staging_sql();
    log::debug!("destination: {sql}");
    tx.batch_execute(&sql)
        .context("failed to create the temporary table")?;

    let copy_out = plan.copy_out_sql(range);
    let copy_in = plan.copy_in_sql();
    log::debug!("source: {copy_out}");
    log::debug!("destination: {copy_in}");
    let reader = source
        .copy_out(&copy_out)
        .context("failed to start COPY on the source")?;
    let mut reader = Progress::new(reader, label.to_owned());
    let mut writer = tx
        .copy_in(&copy_in)
        .context("failed to start COPY on the destination")?;
    io::copy(&mut reader, &mut writer).context("failed to stream the rows")?;
    let copied = writer
        .finish()
        .context("failed to finish COPY on the destination")?;
    let bytes = reader.bytes;
    log::debug!(
        "{label}: copied {} rows ({}) in {}.",
        sdss_db::fmt::thousands(copied as i64),
        sdss_db::fmt::bytes(bytes as f64),
        sdss_db::fmt::seconds(start.elapsed().as_secs_f64())
    );

    let (inserted, conflicts) = if copied == 0 {
        tx.rollback().context("failed to roll back")?;
        (0, 0)
    } else {
        let sql = plan.analyze_staging_sql();
        log::debug!("destination: {sql}");
        tx.batch_execute(&sql)
            .context("failed to analyze the temporary table")?;

        if let Some(sql) = Plan::insert_settings_sql(copied) {
            log::debug!("destination: {sql}");
            tx.batch_execute(sql)
                .context("failed to change the settings of the insert")?;
        }

        let sql = plan.insert_sql(range);
        log::debug!("destination: {sql}");
        let insert_start = Instant::now();
        let row = tx
            .query_one(&sql, &[])
            .context("failed to insert into the final table")?;
        let new = row.get::<_, i64>(0) as u64;
        let inserted = row.get::<_, i64>(1) as u64;
        tx.commit().context("failed to commit")?;
        log::debug!(
            "{label}: inserted {} new rows ({} already existed) in {}.",
            sdss_db::fmt::thousands(inserted as i64),
            sdss_db::fmt::thousands(copied.saturating_sub(new) as i64),
            sdss_db::fmt::seconds(insert_start.elapsed().as_secs_f64())
        );
        let conflicts = new.saturating_sub(inserted);
        if conflicts > 0 {
            log::warn!(
                "{label}: {} rows not in the final table by key were not inserted because \
                 they conflict with a unique constraint (e.g. the primary key) of the final \
                 table. The key ({}) may not identify the rows in the same way on both \
                 databases.",
                sdss_db::fmt::thousands(conflicts as i64),
                plan.key.join(", ")
            );
        }
        (inserted, conflicts)
    };

    Ok(Stats {
        copied,
        inserted,
        conflicts,
        bytes,
        elapsed: start.elapsed(),
    })
}

/// Counts the bytes read and logs the progress periodically.
struct Progress<R> {
    inner: R,
    label: String,
    bytes: u64,
    start: Instant,
    last_log: Instant,
}

impl<R> Progress<R> {
    fn new(inner: R, label: String) -> Self {
        let now = Instant::now();
        Self {
            inner,
            label,
            bytes: 0,
            start: now,
            last_log: now,
        }
    }
}

impl<R: Read> Read for Progress<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if crate::interrupt::is_interrupted() {
            return Err(io::Error::other("interrupted"));
        }
        let n = self.inner.read(buf)?;
        self.bytes += n as u64;
        if self.last_log.elapsed() >= PROGRESS_INTERVAL {
            self.last_log = Instant::now();
            let elapsed = self.start.elapsed().as_secs_f64();
            log::info!(
                "{}: {} streamed in {} ({}/s).",
                self.label,
                sdss_db::fmt::bytes(self.bytes as f64),
                sdss_db::fmt::seconds(elapsed),
                sdss_db::fmt::bytes(self.bytes as f64 / elapsed)
            );
        }
        Ok(n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn summary() {
        let stats = Stats {
            copied: 1_234_567,
            inserted: 1_000,
            conflicts: 0,
            bytes: 2_000_000,
            elapsed: Duration::from_secs(5),
        };
        assert_eq!(
            stats.summary(),
            format!(
                "1,234,567 rows, 1,000 new ({} in {})",
                sdss_db::fmt::bytes(2e6),
                sdss_db::fmt::seconds(5.0)
            )
        );

        let stats = Stats {
            conflicts: 332,
            ..stats
        };
        assert_eq!(
            stats.summary(),
            format!(
                "1,234,567 rows, 1,000 new, 332 conflicting ({} in {})",
                sdss_db::fmt::bytes(2e6),
                sdss_db::fmt::seconds(5.0)
            )
        );
    }
}
