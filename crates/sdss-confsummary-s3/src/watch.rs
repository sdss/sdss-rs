//! Polling the directory and moving the `confSummary` files to the bucket.
//!
//! The directory is listed at a fixed interval instead of watched with inotify, which
//! does not report changes made by other hosts on NFS.

use std::collections::HashMap;
use std::io::ErrorKind;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant, SystemTime};

use anyhow::{Context, bail};
use bytes::Bytes;

use crate::interrupt;
use crate::local_copy::LocalCopy;
use crate::s3::Client;
use crate::summary::{self, Summary};

/// Longest wait before retrying a file that failed.
const MAX_BACKOFF: Duration = Duration::from_secs(15 * 60);

/// Identifies the version of a file, to notice if it is replaced or modified.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Fingerprint {
    dev: u64,
    ino: u64,
    len: u64,
    modified: Option<SystemTime>,
}

impl Fingerprint {
    fn of(metadata: &std::fs::Metadata) -> Self {
        Self {
            dev: metadata.dev(),
            ino: metadata.ino(),
            len: metadata.len(),
            modified: metadata.modified().ok(),
        }
    }
}

/// A file that failed, and when to try it again.
#[derive(Debug)]
struct Retry {
    fingerprint: Fingerprint,
    failures: u32,
    next: Instant,
}

/// What happened to a file.
#[derive(Debug, PartialEq, Eq)]
enum Outcome {
    /// Uploaded and deleted.
    Moved,
    /// Left for the next poll (for example, because it changed).
    Postponed,
}

pub struct Watchdog {
    client: Client,
    directory: PathBuf,
    interval: Duration,
    min_age: Duration,
    /// Number of files processed at a time.
    jobs: usize,
    /// Where the uploaded files are also copied. The copies are made one at a time, so
    /// that at most one of them blocks if the directory does not respond.
    local_copy: Option<Mutex<LocalCopy>>,
    retries: Mutex<HashMap<PathBuf, Retry>>,
    /// Whether listing the directory failed in the last poll, to log it only once.
    listing_failed: bool,
}

impl Watchdog {
    pub fn new(
        client: Client,
        directory: PathBuf,
        interval: Duration,
        min_age: Duration,
        jobs: usize,
        local_copy: Option<LocalCopy>,
    ) -> Self {
        Self {
            client,
            directory,
            interval,
            min_age,
            jobs,
            local_copy: local_copy.map(Mutex::new),
            retries: Mutex::new(HashMap::new()),
            listing_failed: false,
        }
    }

    /// Polls the directory until interrupted.
    pub fn run(&mut self) {
        while !interrupt::is_interrupted() {
            self.poll();
            interrupt::sleep(self.interval);
        }
    }

    /// Processes the files in the directory once, up to `jobs` at a time. Returns
    /// the number of files (or directory listings) that failed.
    pub fn poll(&mut self) -> usize {
        let files = match list(&self.directory) {
            Ok(files) => {
                if self.listing_failed {
                    log::info!(
                        "{} can be listed again.",
                        self.directory.display()
                    );
                    self.listing_failed = false;
                }
                files
            }
            Err(err) => {
                if !self.listing_failed {
                    log::error!("{err:#}. Retrying silently until it succeeds.");
                    self.listing_failed = true;
                }
                return 1;
            }
        };
        self.retries
            .get_mut()
            .unwrap()
            .retain(|path, _| files.contains(path));

        let failed = AtomicUsize::new(0);
        let jobs = self.jobs.min(files.len());
        let queue = Mutex::new(files.into_iter());
        let this = &*self;
        std::thread::scope(|scope| {
            for _ in 0..jobs {
                scope.spawn(|| {
                    while !interrupt::is_interrupted() {
                        let Some(path) = queue.lock().unwrap().next() else {
                            break;
                        };
                        if !this.try_process(path) {
                            failed.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                });
            }
        });
        failed.into_inner()
    }

    /// Processes a file, unless it is too recent or it failed and it is not yet time to
    /// try it again. If it fails, logs the error, schedules the retry and returns `false`.
    fn try_process(&self, path: PathBuf) -> bool {
        let metadata = match std::fs::metadata(&path) {
            Ok(metadata) => metadata,
            // Deleted since it was listed.
            Err(err) if err.kind() == ErrorKind::NotFound => return true,
            Err(err) => {
                log::error!(
                    "{}: failed to read its metadata: {err}",
                    path.display()
                );
                return false;
            }
        };
        let fingerprint = Fingerprint::of(&metadata);
        if let Some(retry) = self.retries.lock().unwrap().get(&path)
            && retry.fingerprint == fingerprint
            && Instant::now() < retry.next
        {
            return true;
        }
        if !old_enough(&metadata, self.min_age) {
            return true;
        }
        // The lock on the retries must not be held while processing the file.
        let result = self.process(&path, fingerprint);
        let mut retries = self.retries.lock().unwrap();
        match result {
            Ok(Outcome::Moved) => {
                retries.remove(&path);
                true
            }
            Ok(Outcome::Postponed) => true,
            Err(err) => {
                let failures = match retries.get(&path) {
                    Some(retry) if retry.fingerprint == fingerprint => retry.failures + 1,
                    _ => 1,
                };
                let delay = backoff(self.interval, failures);
                log::error!(
                    "{}: {err:#}. Retrying in {} s.",
                    path.display(),
                    delay.as_secs()
                );
                retries.insert(
                    path,
                    Retry {
                        fingerprint,
                        failures,
                        next: Instant::now() + delay,
                    },
                );
                false
            }
        }
    }

    /// Uploads a file, checks that the object in the bucket matches it, copies it to the
    /// local copy directory, if any, and deletes it.
    fn process(&self, path: &Path, fingerprint: Fingerprint) -> anyhow::Result<Outcome> {
        let file_name = path
            .file_name()
            .and_then(|name| name.to_str())
            .context("invalid file name")?;
        let data = match std::fs::read(path) {
            Ok(data) => Bytes::from(data),
            Err(err) if err.kind() == ErrorKind::NotFound => return Ok(Outcome::Postponed),
            Err(err) => return Err(err).context("failed to read the file"),
        };
        if data.len() as u64 != fingerprint.len {
            log::debug!("{}: changed while reading it.", path.display());
            return Ok(Outcome::Postponed);
        }

        let summary = Summary::read(data.clone())?;
        if let Some(id) = summary::file_name_configuration_id(file_name)
            && id != summary.configuration_id
        {
            bail!(
                "the configuration ID in the file name does not match the one in the file ({})",
                summary.configuration_id
            );
        }
        let relative = summary.path(file_name);
        let key = self.client.bucket().key(&relative);
        let url = self.client.upload(&key, &data)?;
        log::info!("{}: uploaded to {url}.", path.display());

        // The local copy is best effort: the file is already safe in the bucket, so a
        // failure must not keep it in the staging directory and upload it again.
        if let Some(local_copy) = &self.local_copy {
            let result = local_copy.lock().unwrap().copy(&relative, data);
            match result {
                Ok(copy) => log::info!(
                    "{}: copied to {}.",
                    path.display(),
                    copy.display()
                ),
                Err(err) => log::error!(
                    "{}: failed to make the local copy: {err:#}. It will not be retried.",
                    path.display()
                ),
            }
        }

        // Only delete the file if it is the one that was uploaded: jaeger replaces the
        // staged file if the configuration is written again.
        match std::fs::metadata(path) {
            Ok(metadata) if Fingerprint::of(&metadata) == fingerprint => {
                std::fs::remove_file(path).context("failed to delete the file")?;
                log::debug!("{}: deleted.", path.display());
                Ok(Outcome::Moved)
            }
            Ok(_) => {
                log::warn!(
                    "{}: replaced while uploading it; uploading it again.",
                    path.display()
                );
                Ok(Outcome::Postponed)
            }
            Err(err) if err.kind() == ErrorKind::NotFound => {
                log::warn!("{}: deleted by another process.", path.display());
                Ok(Outcome::Moved)
            }
            Err(err) => Err(err).context("failed to read its metadata"),
        }
    }
}

/// The `confSummary` files in a directory, sorted by name.
fn list(directory: &Path) -> anyhow::Result<Vec<PathBuf>> {
    let entries = std::fs::read_dir(directory)
        .with_context(|| format!("failed to list {}", directory.display()))?;
    let mut files = Vec::new();
    for entry in entries {
        let entry = entry.with_context(|| format!("failed to list {}", directory.display()))?;
        let is_file = entry.file_type().is_ok_and(|kind| kind.is_file());
        let matches = entry
            .file_name()
            .to_str()
            .is_some_and(summary::is_summary_file);
        if is_file && matches {
            files.push(entry.path());
        }
    }
    files.sort();
    Ok(files)
}

/// Whether a file was last modified at least `min_age` ago. A modification time in the
/// future, because the clocks of the NFS server and this host differ, counts as old
/// enough: jaeger writes the files atomically anyway.
fn old_enough(metadata: &std::fs::Metadata, min_age: Duration) -> bool {
    let Ok(modified) = metadata.modified() else {
        return true;
    };
    SystemTime::now()
        .duration_since(modified)
        .map_or(true, |age| age >= min_age)
}

/// Wait before retrying a file that failed `failures` times: the interval, doubled for
/// each failure after the first, up to [`MAX_BACKOFF`].
fn backoff(interval: Duration, failures: u32) -> Duration {
    let factor = 1u32 << failures.saturating_sub(1).min(20);
    interval.saturating_mul(factor).min(MAX_BACKOFF)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backoff_delays() {
        let interval = Duration::from_secs(5);
        assert_eq!(backoff(interval, 1), Duration::from_secs(5));
        assert_eq!(backoff(interval, 2), Duration::from_secs(10));
        assert_eq!(backoff(interval, 4), Duration::from_secs(40));
        assert_eq!(backoff(interval, 100), MAX_BACKOFF);
    }
}
