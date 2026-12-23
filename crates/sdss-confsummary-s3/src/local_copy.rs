//! The local copy of the uploaded files kept by `watch --local-copy`.
//!
//! The copy is best effort and must never keep `watch` from moving the files to the
//! bucket. Everything that touches the directory runs in its own thread and is waited for
//! only up to a timeout, since a filesystem that does not respond can block forever.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, TryRecvError};
use std::time::Duration;

use anyhow::{Context, bail};
use bytes::Bytes;

use crate::sync::write_atomic;

/// Longest wait for a copy.
const TIMEOUT: Duration = Duration::from_secs(30);

pub struct LocalCopy {
    directory: PathBuf,
    timeout: Duration,
    /// An operation that timed out and may still be running. No other is started until it
    /// ends, so that blocked threads do not accumulate.
    blocked: Option<Receiver<anyhow::Result<()>>>,
}

impl LocalCopy {
    pub fn new(directory: PathBuf) -> Self {
        Self {
            directory,
            timeout: TIMEOUT,
            blocked: None,
        }
    }

    /// Checks that the directory exists.
    pub fn check(&mut self) -> anyhow::Result<()> {
        let directory = self.directory.clone();
        self.run(move || check_directory(&directory))
    }

    /// Writes `data` to the path `relative` inside the directory, replacing any existing
    /// file. Returns the path of the copy.
    pub fn copy(&mut self, relative: &str, data: Bytes) -> anyhow::Result<PathBuf> {
        let directory = self.directory.clone();
        let copy = directory.join(relative);
        let path = copy.clone();
        self.run(move || {
            // Do not create it: it may be in a volume that is not mounted.
            check_directory(&directory)?;
            write_atomic(&path, |temp| {
                std::fs::write(temp, &data)
                    .with_context(|| format!("failed to write {}", temp.display()))
            })
        })?;
        Ok(copy)
    }

    /// Runs `operation` in a thread, waiting for it up to the timeout.
    fn run(
        &mut self,
        operation: impl FnOnce() -> anyhow::Result<()> + Send + 'static,
    ) -> anyhow::Result<()> {
        if let Some(blocked) = &self.blocked
            && matches!(blocked.try_recv(), Err(TryRecvError::Empty))
        {
            bail!(
                "{} is still not responding",
                self.directory.display()
            );
        }
        self.blocked = None;

        let (sender, receiver) = mpsc::channel();
        std::thread::Builder::new()
            .name("local-copy".to_owned())
            .spawn(move || {
                // Fails if it timed out and the receiver was dropped.
                let _ = sender.send(operation());
            })
            .context("failed to start a thread")?;
        match receiver.recv_timeout(self.timeout) {
            Ok(result) => result,
            Err(RecvTimeoutError::Timeout) => {
                self.blocked = Some(receiver);
                bail!(
                    "{} did not respond in {} s",
                    self.directory.display(),
                    self.timeout.as_secs_f32()
                );
            }
            Err(RecvTimeoutError::Disconnected) => bail!("the thread panicked"),
        }
    }
}

fn check_directory(directory: &Path) -> anyhow::Result<()> {
    if !directory.is_dir() {
        bail!("{} is not a directory", directory.display());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::*;

    #[test]
    fn blocked_directory() {
        let directory = std::env::temp_dir().join(format!(
            "sdss-confsummary-s3-blocked-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&directory);
        std::fs::create_dir_all(&directory).unwrap();
        // Opening a FIFO to write blocks until it is opened to read.
        let fifo = directory.join(".a.parquet.part");
        let status = std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap();
        assert!(status.success());

        let mut local_copy = LocalCopy::new(directory.clone());
        local_copy.timeout = Duration::from_millis(200);
        let data = Bytes::from_static(b"data");
        let error = local_copy.copy("a.parquet", data.clone()).unwrap_err();
        assert!(
            error.to_string().contains("did not respond"),
            "{error}"
        );
        // While it is blocked, other copies fail without starting.
        let error = local_copy.copy("b.parquet", data.clone()).unwrap_err();
        assert!(
            error.to_string().contains("still not responding"),
            "{error}"
        );
        assert!(!directory.join("b.parquet").exists());

        // Unblock it: the copies work again.
        assert_eq!(std::fs::read(&fifo).unwrap(), b"data");
        local_copy.timeout = Duration::from_secs(10);
        let start = Instant::now();
        while local_copy.copy("b.parquet", data.clone()).is_err() {
            assert!(start.elapsed() < Duration::from_secs(10));
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(
            std::fs::read(directory.join("b.parquet")).unwrap(),
            b"data"
        );
        std::fs::remove_dir_all(&directory).unwrap();
    }

    #[test]
    fn panics_are_errors() {
        let mut local_copy = LocalCopy::new(PathBuf::from("/"));
        let error = local_copy.run(|| panic!("test")).unwrap_err();
        assert!(error.to_string().contains("panicked"), "{error}");
        assert!(local_copy.check().is_ok());
    }
}
