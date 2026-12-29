//! Whether a sync goes on, for those who only see it from the outside. What it knows about the folder can be
//! old and still true, for example while it sends one large file.

use std::{
    sync::atomic::{AtomicU32, AtomicU64, Ordering::Relaxed},
    thread,
    time::Duration,
};

use rustix::time::{ClockId, clock_gettime};

/// How often [`watch`] looks.
const INTERVAL: Duration = Duration::from_secs(10);

/// How many times in a row it may find nothing.
const PATIENCE: u32 = 12;

/// More than [`watch`] itself needs in that time.
const WORK: Duration = Duration::from_millis(5);

static BEATS: AtomicU64 = AtomicU64::new(0);

/// How many wait for the server now.
static WAITING: AtomicU32 = AtomicU32::new(0);

/// It goes on, though it may not have done anything that takes time.
pub(crate) fn beat() {
    BEATS.fetch_add(1, Relaxed);
}

/// `read` returns when something has arrived.
pub(crate) fn wait<T>(read: impl FnOnce() -> T) -> T {
    WAITING.fetch_add(1, Relaxed);
    let result = read();
    WAITING.fetch_sub(1, Relaxed);
    beat();
    result
}

/// Calls `tell` again and again until this process does nothing for two minutes, and as soon as it does
/// something again. The server can need longer for an answer, for example to verify a large file. So if
/// this process waits for that, `is_there` decides, which asks the server.
pub fn watch(is_there: impl Fn() -> bool, tell: impl Fn()) {
    let (mut last, mut quiet) = ((0, Duration::ZERO), 0);
    loop {
        let now = (BEATS.load(Relaxed), work());
        if now.0 != last.0 || now.1 > last.1 + WORK {
            (last, quiet) = (now, 0);
        }
        if quiet < PATIENCE || WAITING.load(Relaxed) > 0 && is_there() {
            tell();
        }
        // The question itself does not count.
        if quiet >= PATIENCE {
            last = (BEATS.load(Relaxed), work());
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
