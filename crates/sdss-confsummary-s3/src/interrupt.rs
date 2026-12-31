//! Ctrl-C and `SIGTERM` handling. The first signal stops `watch` after the files being
//! processed, and `sync` after the objects being downloaded; a second one exits
//! immediately. A file interrupted before it is deleted is uploaded again on the next
//! start, and an object interrupted before it is downloaded is downloaded by the next
//! sync.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

static INTERRUPTED: AtomicBool = AtomicBool::new(false);

/// Installs the signal handler.
pub fn install() -> anyhow::Result<()> {
    ctrlc::set_handler(|| {
        if INTERRUPTED.swap(true, Ordering::SeqCst) {
            std::process::exit(130);
        }
        log::info!("Interrupted: stopping.");
    })?;
    Ok(())
}

pub fn is_interrupted() -> bool {
    INTERRUPTED.load(Ordering::SeqCst)
}

/// Sleeps for `duration`, or until interrupted.
pub fn sleep(duration: Duration) {
    let end = Instant::now() + duration;
    while !is_interrupted() {
        let now = Instant::now();
        if now >= end {
            break;
        }
        std::thread::sleep((end - now).min(Duration::from_millis(200)));
    }
}
