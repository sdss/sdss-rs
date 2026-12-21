//! `--check`: tests the connection to the bucket and that the credentials can write to
//! it, without watching the directory.

use crate::s3::Client;

/// Name of the object written by the check, directly under the prefix. It is always the
/// same, so that at most one is left if it cannot be deleted.
pub const CHECK_OBJECT: &str = ".sdss-confsummary-s3-watchdog-check";

/// Uploads a small object and checks it as the `confSummary` files are checked, then
/// tries to delete it. Failing to delete it is only a warning, since the watchdog does
/// not need permission to delete objects.
pub fn check(client: &Client) -> anyhow::Result<()> {
    let key = client.bucket().key(CHECK_OBJECT);
    let data = format!(
        "Written by {} v{} at {} to check write access. It can be deleted.\n",
        env!("CARGO_PKG_NAME"),
        env!("CARGO_PKG_VERSION"),
        jiff::Timestamp::now()
    );
    log::info!("Checking write access to {}.", client.bucket());
    let url = client.upload(&key, data.as_bytes())?;
    log::info!("Uploaded and verified {url}.");
    match client.delete_object(&key) {
        Ok(()) => log::info!("Deleted {url}."),
        Err(err) => log::warn!(
            "{err:#}. The check object is left in the bucket; the watchdog does not need \
             to delete objects."
        ),
    }
    log::info!("{} is reachable and writable.", client.bucket());
    Ok(())
}
