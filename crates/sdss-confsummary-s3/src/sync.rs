//! `sync`: copies the objects under the prefix of the bucket to a local directory,
//! skipping those that were already copied and have not changed since.
//!
//! An object is copied to the path of its key relative to the prefix. The modification
//! time of the copy is set to the `LastModified` time of the object, so an object is
//! skipped if a file with its size and modification time (to the second) already exists.
//! Files that are not in the bucket are left alone.

use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, mpsc};
use std::time::SystemTime;

use anyhow::{Context, bail};
use md5::{Digest, Md5};

use crate::check::CHECK_OBJECT;
use crate::interrupt;
use crate::s3::{self, Client, Object};

/// What happened to an object.
enum Outcome {
    Downloaded,
    UpToDate,
    /// Not meant to be copied.
    Skipped,
}

/// Copies the objects under the prefix of the bucket to `directory`, with up to `jobs`
/// downloads at a time. The objects are downloaded while the bucket is being listed,
/// which can take long if it has many. Fails if the listing or any object failed, after
/// trying all the objects listed.
pub fn sync(client: &Client, directory: &Path, jobs: usize) -> anyhow::Result<()> {
    let bucket = client.bucket();
    // The trailing slash keeps `s3://bucket/prefix` from matching `prefix2/...`.
    let prefix = if bucket.prefix.is_empty() {
        String::new()
    } else {
        format!("{}/", bucket.prefix)
    };

    let failed = AtomicUsize::new(0);
    let up_to_date = AtomicUsize::new(0);
    let downloaded = AtomicUsize::new(0);
    let (sender, receiver) = mpsc::channel::<Object>();
    let receiver = Mutex::new(receiver);
    log::info!("Listing the objects in {bucket}.");
    let listing = std::thread::scope(|scope| {
        for _ in 0..jobs.max(1) {
            scope.spawn(|| {
                while !interrupt::is_interrupted() {
                    // Fails when the listing has ended and the queue is empty.
                    let Ok(object) = receiver.lock().unwrap().recv() else {
                        break;
                    };
                    match sync_object(client, directory, &prefix, &object) {
                        Ok(Outcome::Downloaded) => {
                            downloaded.fetch_add(1, Ordering::Relaxed);
                        }
                        Ok(Outcome::UpToDate) => {
                            up_to_date.fetch_add(1, Ordering::Relaxed);
                        }
                        Ok(Outcome::Skipped) => {}
                        Err(err) => {
                            failed.fetch_add(1, Ordering::Relaxed);
                            log::error!("{}: {err:#}", client.url(&object.key));
                        }
                    }
                }
            });
        }

        let mut listed = 0;
        let result = client.list_objects(&prefix, |objects| {
            listed += objects.len();
            log::debug!("{listed} object(s) listed so far.");
            for object in objects {
                // Only fails if the receiver was dropped, and it outlives the threads.
                let _ = sender.send(object);
            }
            !interrupt::is_interrupted()
        });
        // Lets the threads end once the queue is empty.
        drop(sender);
        if result.is_ok() && !interrupt::is_interrupted() {
            log::info!("Finished listing: {listed} object(s).");
        }
        result
    });

    let downloaded = downloaded.into_inner();
    let up_to_date = up_to_date.into_inner();
    let failed = failed.into_inner();
    if interrupt::is_interrupted() {
        bail!("interrupted after downloading {downloaded} object(s)");
    }
    listing.with_context(|| {
        format!("failed to list {bucket} ({failed} object(s) failed; {downloaded} downloaded)")
    })?;
    if failed > 0 {
        bail!("{failed} object(s) failed; {downloaded} downloaded");
    }
    log::info!(
        "Synced {bucket} to {}: {downloaded} object(s) downloaded, {up_to_date} up to date.",
        directory.display()
    );
    Ok(())
}

/// Downloads an object to its path in `directory`, unless it is up to date.
fn sync_object(
    client: &Client,
    directory: &Path,
    prefix: &str,
    object: &Object,
) -> anyhow::Result<Outcome> {
    let Some(relative) = object.key.strip_prefix(prefix) else {
        return Ok(Outcome::Skipped);
    };
    // Directory markers and the object written by `check`.
    if relative.is_empty() || relative.ends_with('/') || relative == CHECK_OBJECT {
        return Ok(Outcome::Skipped);
    }
    let path = local_path(directory, relative)?;
    if is_up_to_date(&path, object) {
        return Ok(Outcome::UpToDate);
    }
    download(client, object, &path)?;
    log::info!(
        "{}: downloaded to {}.",
        client.url(&object.key),
        path.display()
    );
    Ok(Outcome::Downloaded)
}

/// The local path of the key `relative` (relative to the prefix). Fails for keys that
/// cannot be mapped to a path inside `directory`.
fn local_path(directory: &Path, relative: &str) -> anyhow::Result<PathBuf> {
    let mut path = directory.to_path_buf();
    for part in relative.split('/') {
        if part.is_empty() || part == "." || part == ".." || part.contains('\0') {
            bail!("the key cannot be copied to a local path");
        }
        path.push(part);
    }
    Ok(path)
}

/// Whether `path` is a file with the size and modification time (to the second) of the
/// object.
fn is_up_to_date(path: &Path, object: &Object) -> bool {
    let Ok(metadata) = std::fs::metadata(path) else {
        return false;
    };
    let modified = metadata
        .modified()
        .ok()
        .and_then(|modified| jiff::Timestamp::try_from(modified).ok());
    metadata.is_file()
        && metadata.len() == object.size
        && modified.is_some_and(|modified| modified.as_second() == object.last_modified.as_second())
}

/// Downloads an object to a temporary file next to `path`, checks it against the size
/// and ETag of the listing, sets its modification time to that of the object, and moves
/// it to `path`.
fn download(client: &Client, object: &Object, path: &Path) -> anyhow::Result<()> {
    write_atomic(path, |temp| download_to(client, object, temp))
}

/// Creates or replaces `path` atomically: `write` writes a hidden temporary file next to
/// it, which is then moved into place, or deleted if anything fails. The parent
/// directories are created as needed.
pub fn write_atomic(
    path: &Path,
    write: impl FnOnce(&Path) -> anyhow::Result<()>,
) -> anyhow::Result<()> {
    let (Some(parent), Some(file_name)) = (path.parent(), path.file_name()) else {
        bail!("invalid path {}", path.display());
    };
    std::fs::create_dir_all(parent)
        .with_context(|| format!("failed to create {}", parent.display()))?;
    let mut temp_name = std::ffi::OsString::from(".");
    temp_name.push(file_name);
    temp_name.push(".part");
    let temp = parent.join(temp_name);

    let result = write(&temp).and_then(|()| {
        std::fs::rename(&temp, path)
            .with_context(|| format!("failed to move the file to {}", path.display()))
    });
    if result.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    result
}

fn download_to(client: &Client, object: &Object, temp: &Path) -> anyhow::Result<()> {
    let file =
        File::create(temp).with_context(|| format!("failed to create {}", temp.display()))?;
    let mut writer = HashingWriter {
        inner: BufWriter::new(file),
        md5: Md5::new(),
    };
    let size = client.get_object(&object.key, &mut writer)?;
    let file = writer
        .inner
        .into_inner()
        .map_err(|err| err.into_error())
        .with_context(|| format!("failed to write {}", temp.display()))?;

    // Like the listing, the object may have changed since; it is then downloaded
    // again by the next sync.
    if size != object.size {
        bail!(
            "downloaded {size} bytes, but the object has {} (it may have changed since it \
             was listed)",
            object.size
        );
    }
    let md5 = s3::hex(&writer.md5.finalize());
    if let Some(etag) = &object.etag
        && s3::is_md5_etag(etag)
        && etag != &md5
    {
        bail!(
            "the MD5 of the downloaded data ({md5}) is not the ETag of the object ({etag}); \
             it may have changed since it was listed"
        );
    }
    let modified = SystemTime::try_from(object.last_modified)
        .context("invalid modification time of the object")?;
    file.set_modified(modified).with_context(|| {
        format!(
            "failed to set the modification time of {}",
            temp.display()
        )
    })?;
    Ok(())
}

/// A writer that computes the MD5 of the data written to it.
struct HashingWriter<W> {
    inner: W,
    md5: Md5,
}

impl<W: Write> Write for HashingWriter<W> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let written = self.inner.write(buf)?;
        self.md5.update(&buf[..written]);
        Ok(written)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.inner.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_paths() {
        let directory = Path::new("/data");
        assert_eq!(
            local_path(
                directory,
                "summary_files/apo/012XXX/0123XX/a.parquet"
            )
            .unwrap(),
            Path::new("/data/summary_files/apo/012XXX/0123XX/a.parquet")
        );
        assert_eq!(
            local_path(directory, ".hidden").unwrap(),
            Path::new("/data/.hidden")
        );
        for key in ["../a", "a/../../b", "a//b", "./a", "/a", "a\0b"] {
            assert!(local_path(directory, key).is_err(), "{key:?}");
        }
    }
}
