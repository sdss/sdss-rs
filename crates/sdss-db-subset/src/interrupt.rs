//! Ctrl-C (and `SIGTERM`) handling, so that autovacuum is restored when the copy is
//! interrupted.
//!
//! The first signal makes the copy stop at the next check (while streaming rows, or
//! between chunks and tables); a statement running on a server, like the insert into the
//! final table, finishes first. The program then restores autovacuum and exits with an
//! error. A second signal exits immediately, printing the statements that restore
//! autovacuum.

use std::sync::atomic::{AtomicBool, Ordering};

use crate::autovacuum;

static INTERRUPTED: AtomicBool = AtomicBool::new(false);

/// Installs the signal handler.
pub fn install() -> anyhow::Result<()> {
    ctrlc::set_handler(|| {
        if INTERRUPTED.swap(true, Ordering::SeqCst) {
            let pending = autovacuum::pending_restore();
            if !pending.is_empty() {
                eprintln!("Autovacuum was not restored. Restore it on the destination with:");
                for sql in pending {
                    eprintln!("{sql};");
                }
            }
            std::process::exit(130);
        }
        log::warn!(
            "Interrupted: stopping and restoring autovacuum. Press Ctrl-C again to exit \
             immediately."
        );
    })?;
    Ok(())
}

pub fn is_interrupted() -> bool {
    INTERRUPTED.load(Ordering::SeqCst)
}

/// Fails if the program was interrupted.
pub fn check() -> anyhow::Result<()> {
    if is_interrupted() {
        anyhow::bail!("interrupted");
    }
    Ok(())
}
