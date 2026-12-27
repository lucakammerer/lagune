//! For tests that open again what is locked.

use std::{
    io::{self, ErrorKind},
    thread,
    time::{Duration, Instant},
};

/// A process that another test has just started has a copy of the lock for a moment, so this tries again
/// for a while.
pub fn wait_for_lock<T>(mut open: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    let start = Instant::now();
    loop {
        match open() {
            Err(error)
                if error.kind() == ErrorKind::WouldBlock
                    && start.elapsed() < Duration::from_secs(10) =>
            {
                thread::sleep(Duration::from_millis(1));
            }
            result => return result,
        }
    }
}
