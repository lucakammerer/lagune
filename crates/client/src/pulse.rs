//! Whether a sync goes on, for those who only see it from the outside. What it knows about the folder can be
//! old and still true, for example while it sends one large file.

use std::{
    sync::atomic::{AtomicU64, Ordering::Relaxed},
    thread,
    time::Duration,
};

use rustix::time::{ClockId, clock_gettime};

/// How often [`watch`] looks.
const INTERVAL: Duration = Duration::from_secs(10);

/// How many times in a row it may find nothing. The server can need a while for an answer.
const PATIENCE: u32 = 12;

/// More than [`watch`] itself needs in that time.
const WORK: Duration = Duration::from_millis(5);

static BEATS: AtomicU64 = AtomicU64::new(0);

/// It goes on, though it may not have done anything that takes time.
pub(crate) fn beat() {
    BEATS.fetch_add(1, Relaxed);
}

/// Calls `tell` again and again until this process does nothing for two minutes, for example because an
/// answer never comes, and as soon as it does something again.
pub fn watch(mut tell: impl FnMut()) {
    let (mut last, mut quiet) = ((0, Duration::ZERO), 0);
    loop {
        let (beats, work) = (BEATS.load(Relaxed), work());
        if beats != last.0 || work > last.1 + WORK {
            (last, quiet) = ((beats, work), 0);
        }
        if quiet < PATIENCE {
            tell();
        }
        quiet += 1;
        thread::sleep(INTERVAL);
    }
}

/// How long this process has been running on any processor. Reading and comparing files needs that.
fn work() -> Duration {
    let time = clock_gettime(ClockId::ProcessCPUTime);
    time.try_into().expect("it never runs backwards")
}
