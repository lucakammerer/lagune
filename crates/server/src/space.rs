//! How much of the disk has to stay free. Otherwise one large upload could end everything else on the
//! computer, and nobody could even sign in to delete it.

use std::{
    io::{self, ErrorKind},
    path::PathBuf,
    sync::Mutex,
};

use protocol::Refusal;
use rusqlite::ErrorCode;

use crate::{Error, lock};

/// What a file needs at least, and its name in a folder too.
const BLOCK: u64 = 4096;

pub struct Space {
    keep: u64,
    free: Box<dyn Fn() -> io::Result<u64> + Send + Sync>,
    /// For what is being written now. `free` may not know of it yet.
    reserved: Mutex<u64>,
}

/// Without a limit.
impl Default for Space {
    fn default() -> Self {
        Self::measured(0, || Ok(u64::MAX))
    }
}

impl Space {
    /// Leaves at least `keep` bytes free on the disk with `folder`.
    pub fn new(folder: PathBuf, keep: u64) -> Self {
        Self::measured(keep, move || {
            let disk = rustix::fs::statvfs(&folder)?;
            // Not what only the administrator may use.
            Ok(disk.f_bavail.saturating_mul(disk.f_frsize))
        })
    }

    /// The same if `free` says how many bytes are left, for tests.
    pub fn measured(keep: u64, free: impl Fn() -> io::Result<u64> + Send + Sync + 'static) -> Self {
        Self {
            keep,
            free: Box::new(free),
            reserved: Mutex::default(),
        }
    }

    /// Fails if there is not enough space for `bytes` more. Others can still take it.
    pub(crate) fn check(&self, bytes: u64) -> Result<(), Error> {
        self.reserve(bytes).map(|_| ())
    }

    /// The same, but as long as somebody has the result, nobody else gets this space.
    pub(crate) fn reserve(&self, bytes: u64) -> Result<Reserved<'_>, Error> {
        let bytes = bytes.saturating_add(2 * BLOCK);
        let mut reserved = lock(&self.reserved);
        let after = reserved.saturating_add(bytes);
        if self.keep > 0 && (self.free)()? < self.keep.saturating_add(after) {
            return Err(Refusal::Full.into());
        }
        *reserved = after;
        Ok(Reserved { space: self, bytes })
    }
}

pub(crate) struct Reserved<'a> {
    space: &'a Space,
    bytes: u64,
}

impl Drop for Reserved<'_> {
    fn drop(&mut self) {
        let mut reserved = lock(&self.space.reserved);
        *reserved = reserved.saturating_sub(self.bytes);
    }
}

/// Whether the system had no more space, whatever was free before.
pub(crate) fn is_full(error: &Error) -> bool {
    match error {
        Error::Refused(Refusal::Full) => true,
        Error::Storage(error) => matches!(
            error.kind(),
            ErrorKind::StorageFull | ErrorKind::QuotaExceeded
        ),
        Error::Database(error) => error.sqlite_error_code() == Some(ErrorCode::DiskFull),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use std::{
        sync::{
            Arc,
            atomic::{AtomicU64, Ordering},
        },
        thread,
    };

    use super::*;

    const CHUNK: u64 = 1_000_000;

    fn disk(free: u64, keep: u64) -> (Arc<AtomicU64>, Space) {
        let disk = Arc::new(AtomicU64::new(free));
        let same = disk.clone();
        let space = Space::measured(keep, move || Ok(same.load(Ordering::SeqCst)));
        (disk, space)
    }

    #[test]
    fn many_at_once_leave_what_has_to_stay() {
        let keep = 5 * CHUNK;
        let (disk, space) = disk(keep + 20 * CHUNK, keep);
        let stored = AtomicU64::new(0);
        thread::scope(|scope| {
            for _ in 0..32 {
                scope.spawn(|| {
                    // Each goes on until it hears that the disk is full.
                    while let Ok(_reserved) = space.reserve(CHUNK) {
                        thread::yield_now();
                        let before = disk.fetch_sub(CHUNK, Ordering::SeqCst);
                        assert!(before - CHUNK >= keep);
                        stored.fetch_add(1, Ordering::SeqCst);
                    }
                });
            }
        });
        // There is a little more to a file than its bytes. Who came while the last ones were writing was
        // refused, although it would just have fitted.
        let stored = stored.into_inner();
        assert!((1..20).contains(&stored), "{stored}");
        assert_eq!(*lock(&space.reserved), 0);
    }

    #[test]
    fn it_goes_on_when_there_is_space_again() {
        let (disk, space) = disk(3 * CHUNK, 2 * CHUNK);
        assert!(space.check(CHUNK / 2).is_ok());
        let first = space.reserve(CHUNK / 2).unwrap();
        assert!(is_full(&space.check(CHUNK / 2).unwrap_err()));
        drop(first);
        assert!(space.check(CHUNK / 2).is_ok());
        disk.store(CHUNK, Ordering::SeqCst);
        assert!(is_full(&space.check(0).unwrap_err()));
        disk.store(4 * CHUNK, Ordering::SeqCst);
        assert!(space.check(CHUNK).is_ok());
        assert!(is_full(&space.check(u64::MAX).unwrap_err()));
    }

    #[test]
    fn without_a_limit_nobody_asks_the_disk() {
        let space = Space::measured(0, || Err(io::Error::other("asked")));
        assert!(space.check(u64::MAX).is_ok());
    }
}
