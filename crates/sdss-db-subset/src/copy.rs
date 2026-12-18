//! Streams a table subset from the source to the destination.

use std::io::{self, Read};
use std::time::{Duration, Instant};

use anyhow::Context;
use sdss_db::postgres::Client;

use crate::chunks::CatalogidRange;
use crate::plan::Plan;

/// Outcome of copying one table or chunk.
#[derive(Debug, Clone, Copy, Default)]
pub struct Stats {
    /// Rows in the subset, copied to the temporary table.
    pub copied: u64,
    /// Rows inserted into the final table: those not already there.
    pub inserted: u64,
    /// Bytes streamed from the source.
    pub bytes: u64,
    /// Time spent streaming the rows from the source to the temporary table.
    pub streamed: Duration,
    /// Total time, including the insert into the final table.
    pub elapsed: Duration,
}

impl std::ops::AddAssign for Stats {
    fn add_assign(&mut self, other: Self) {
        self.copied += other.copied;
        self.inserted += other.inserted;
        self.bytes += other.bytes;
        self.streamed += other.streamed;
        self.elapsed += other.elapsed;
    }
}

/// Copies the subset of a table, one catalogid range at a time (see [`copy_chunk`]).
/// `label` identifies the table in the log messages.
///
/// Each chunk is committed on its own, so if a chunk fails the previous ones are kept
/// and a new run skips their rows when inserting.
pub fn copy_table(
    source: &mut Client,
    destination: &mut Client,
    plan: &Plan,
    ranges: &[CatalogidRange],
    work_mem: Option<&str>,
    label: &str,
) -> anyhow::Result<Stats> {
    let mut total = Stats::default();
    for (i, range) in ranges.iter().enumerate() {
        crate::interrupt::check()?;
        let label = if ranges.len() > 1 {
            format!("{label}: chunk {}/{}", i + 1, ranges.len())
        } else {
            label.to_owned()
        };
        log::debug!("{label}: copying {range}.");
        let stats = copy_chunk(source, destination, plan, range, work_mem, &label)
            .with_context(|| format!("chunk {}/{} ({range})", i + 1, ranges.len()))?;
        if ranges.len() > 1 {
            log::info!("{label}: {}.", stats.summary());
        }
        total += stats;
    }
    Ok(total)
}

impl Stats {
    /// A one-line summary, e.g.
    /// `1,000 rows, 800 new (1.2 MB streamed at 400 kB/s, 3.4 s in total)`.
    pub fn summary(&self) -> String {
        let streamed = self.streamed.as_secs_f64();
        let rate = if streamed > 0.0 {
            format!(
                " at {}/s",
                sdss_db::fmt::bytes(self.bytes as f64 / streamed)
            )
        } else {
            String::new()
        };
        format!(
            "{} rows, {} new ({} streamed{rate}, {} in total)",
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
    let stream_start = Instant::now();
    let reader = source
        .copy_out(&copy_out)
        .context("failed to start COPY on the source")?;
    let mut reader = Counter::new(reader);
    let mut writer = tx
        .copy_in(&copy_in)
        .context("failed to start COPY on the destination")?;
    io::copy(&mut reader, &mut writer).context("failed to stream the rows")?;
    let copied = writer
        .finish()
        .context("failed to finish COPY on the destination")?;
    let bytes = reader.bytes;
    let streamed = stream_start.elapsed();
    log::debug!(
        "{label}: copied {} rows ({}) in {}.",
        sdss_db::fmt::thousands(copied as i64),
        sdss_db::fmt::bytes(bytes as f64),
        sdss_db::fmt::seconds(start.elapsed().as_secs_f64())
    );

    let inserted = if copied == 0 {
        tx.rollback().context("failed to roll back")?;
        0
    } else {
        let sql = plan.analyze_staging_sql();
        log::debug!("destination: {sql}");
        tx.batch_execute(&sql)
            .context("failed to analyze the temporary table")?;

        let sql = plan.insert_sql();
        log::debug!("destination: {sql}");
        let insert_start = Instant::now();
        let inserted = tx
            .execute(&sql, &[])
            .context("failed to insert into the final table")?;
        tx.commit().context("failed to commit")?;
        log::debug!(
            "{label}: inserted {} new rows ({} already existed) in {}.",
            sdss_db::fmt::thousands(inserted as i64),
            sdss_db::fmt::thousands(copied.saturating_sub(inserted) as i64),
            sdss_db::fmt::seconds(insert_start.elapsed().as_secs_f64())
        );
        inserted
    };

    Ok(Stats {
        copied,
        inserted,
        bytes,
        streamed,
        elapsed: start.elapsed(),
    })
}

/// Counts the bytes read, and stops the stream if the copy is interrupted.
struct Counter<R> {
    inner: R,
    bytes: u64,
}

impl<R> Counter<R> {
    fn new(inner: R) -> Self {
        Self { inner, bytes: 0 }
    }
}

impl<R: Read> Read for Counter<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if crate::interrupt::is_interrupted() {
            return Err(io::Error::other("interrupted"));
        }
        let n = self.inner.read(buf)?;
        self.bytes += n as u64;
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
            bytes: 2_000_000,
            streamed: Duration::from_secs(4),
            elapsed: Duration::from_secs(5),
        };
        assert_eq!(
            stats.summary(),
            format!(
                "1,234,567 rows, 1,000 new ({} streamed at {}/s, {} in total)",
                sdss_db::fmt::bytes(2e6),
                sdss_db::fmt::bytes(5e5),
                sdss_db::fmt::seconds(5.0)
            )
        );
    }

    #[test]
    fn summary_nothing_streamed() {
        let stats = Stats::default();
        assert_eq!(
            stats.summary(),
            format!(
                "0 rows, 0 new ({} streamed, {} in total)",
                sdss_db::fmt::bytes(0.0),
                sdss_db::fmt::seconds(0.0)
            )
        );
    }
}
