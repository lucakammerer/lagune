//! How much of the disk has to stay free. Otherwise one large upload could end everything else on the
//! computer, and nobody could even sign in to delete it.

use std::{
    collections::HashMap,
    io::{self, ErrorKind},
    path::PathBuf,
    sync::{Arc, Mutex, Weak},
    time::{Duration, Instant},
};

use protocol::Refusal;
use rusqlite::ErrorCode;

use crate::{Error, Server, lock};

/// What a file needs at least, and its name in a folder too.
pub(crate) const BLOCK: u64 = 4096;

pub struct Space {
    keep: u64,
    free: Box<dyn Fn() -> io::Result<u64> + Send + Sync>,
    reserved: Mutex<Reservations>,
    /// Everybody who uses it, see [`Server::with_room`].
    servers: Mutex<Vec<Weak<Server>>>,
    /// Held while something goes to make room, see there too. When that was, if it did not help.
    pub(crate) cleared: Mutex<Option<Instant>>,
}

/// For what is being written or still on its way. `free` does not know of it yet.
#[derive(Default)]
struct Reservations {
    /// The key of the next one.
    next: u64,
    /// How many bytes, and until when if nobody gives them back.
    known: HashMap<u64, (u64, Option<Instant>)>,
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
            servers: Mutex::default(),
            cleared: Mutex::default(),
        }
    }

    /// From now on, what was left behind there makes room for others too.
    pub(crate) fn share(&self, server: &Arc<Server>) {
        lock(&self.servers).push(Arc::downgrade(server));
    }

    pub(crate) fn servers(&self) -> Vec<Arc<Server>> {
        let servers = lock(&self.servers);
        servers.iter().filter_map(Weak::upgrade).collect()
    }

    /// Fails if there is not enough space for `bytes` more. As long as somebody has the result, nobody else
    /// gets this space.
    pub(crate) fn reserve(self: &Arc<Self>, bytes: u64) -> Result<Reserved, Error> {
        let bytes = bytes.saturating_add(2 * BLOCK);
        let mut reserved = lock(&self.reserved);
        if self.missing(&mut reserved, bytes)? > 0 {
            return Err(Refusal::Full.into());
        }
        let key = reserved.next;
        reserved.next += 1;
        reserved.known.insert(key, (bytes, None));
        Ok(Reserved {
            space: self.clone(),
            key,
        })
    }

    /// How much more would have to be free for [`Self::reserve`].
    pub(crate) fn missing_for(&self, bytes: u64) -> Result<u64, Error> {
        let bytes = bytes.saturating_add(2 * BLOCK);
        self.missing(&mut lock(&self.reserved), bytes)
    }

    fn missing(&self, reserved: &mut Reservations, bytes: u64) -> Result<u64, Error> {
        let now = Instant::now();
        reserved
            .known
            .retain(|_, (_, end)| end.is_none_or(|end| now < end));
        if self.keep == 0 {
            return Ok(0);
        }
        let others = reserved.known.values().map(|(bytes, _)| *bytes);
        let all = others.fold(bytes, u64::saturating_add);
        Ok(self.keep.saturating_add(all).saturating_sub((self.free)()?))
    }

    /// As if so much time had passed.
    #[cfg(test)]
    pub(crate) fn pass(&self, time: Duration) {
        for (_, end) in lock(&self.reserved).known.values_mut() {
            *end = end.map(|end| end - time);
        }
    }

    /// The same for a file of so many bytes.
    pub(crate) fn reserve_file(self: &Arc<Self>, bytes: u64) -> Result<Reserved, Error> {
        self.reserve(of_file(bytes))
    }
}

/// Each chunk of a file needs a little more than its bytes, and so does the journal in the end.
pub(crate) fn of_file(bytes: u64) -> u64 {
    bytes.saturating_add(bytes / 64 + BLOCK)
}

pub(crate) struct Reserved {
    space: Arc<Space>,
    key: u64,
}

impl Reserved {
    /// Whether there are still so many bytes of it. Not if it has ended.
    pub(crate) fn has(&self, bytes: u64) -> bool {
        let reserved = lock(&self.space.reserved);
        let left = reserved.known.get(&self.key);
        left.is_some_and(|(left, _)| bytes.saturating_add(2 * BLOCK) <= *left)
    }

    /// So many bytes are on the disk now, so `free` knows of them.
    pub(crate) fn use_up(&self, bytes: u64) {
        if let Some((left, _)) = lock(&self.space.reserved).known.get_mut(&self.key) {
            *left = left.saturating_sub(bytes.next_multiple_of(BLOCK));
        }
    }

    /// Ends so much later from now on, for somebody who may never come back.
    pub(crate) fn end_after(&self, time: Duration) {
        if let Some((_, end)) = lock(&self.space.reserved).known.get_mut(&self.key) {
            *end = Some(Instant::now() + time);
        }
    }
}

impl Drop for Reserved {
    fn drop(&mut self) {
        lock(&self.space.reserved).known.remove(&self.key);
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
        sync::atomic::{AtomicU64, Ordering},
        thread,
    };

    use super::*;

    const CHUNK: u64 = 1_000_000;

    fn disk(free: u64, keep: u64) -> (Arc<AtomicU64>, Arc<Space>) {
        let disk = Arc::new(AtomicU64::new(free));
        let same = disk.clone();
        let space = Space::measured(keep, move || Ok(same.load(Ordering::SeqCst)));
        (disk, space.into())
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
        assert!(lock(&space.reserved).known.is_empty());
    }

    #[test]
    fn it_goes_on_when_there_is_space_again() {
        let (disk, space) = disk(3 * CHUNK, 2 * CHUNK);
        assert!(space.reserve(CHUNK / 2).is_ok());
        let first = space.reserve(CHUNK / 2).unwrap();
        assert!(is_full(&space.reserve(CHUNK / 2).err().unwrap()));
        drop(first);
        assert!(space.reserve(CHUNK / 2).is_ok());
        disk.store(CHUNK, Ordering::SeqCst);
        assert!(is_full(&space.reserve(0).err().unwrap()));
        disk.store(4 * CHUNK, Ordering::SeqCst);
        assert!(space.reserve(CHUNK).is_ok());
        assert!(is_full(&space.reserve(u64::MAX).err().unwrap()));
    }

    #[test]
    fn without_a_limit_nobody_asks_the_disk() {
        let space = Arc::new(Space::measured(0, || Err(io::Error::other("asked"))));
        assert!(space.reserve(u64::MAX).is_ok());
    }

    #[test]
    fn a_file_has_its_space_until_it_is_written() {
        let (disk, space) = disk(14 * CHUNK, 2 * CHUNK);
        let file = space.reserve_file(10 * CHUNK).unwrap();
        assert!(space.reserve(2 * CHUNK).is_err());
        for _ in 0..10 {
            assert!(file.has(CHUNK));
            disk.fetch_sub(CHUNK, Ordering::SeqCst);
            file.use_up(CHUNK);
            // The same space does not count twice.
            assert!(space.reserve(CHUNK).is_ok());
            assert!(space.reserve(2 * CHUNK).is_err());
        }
        assert!(!file.has(CHUNK));
        drop(file);
        assert!(space.reserve(2 * CHUNK - 3 * BLOCK).is_ok());
    }

    #[test]
    fn whoever_never_comes_back_keeps_no_space() {
        let (_, space) = disk(4 * CHUNK, CHUNK);
        let gone = space.reserve(2 * CHUNK).unwrap();
        gone.end_after(Duration::from_millis(100));
        assert!(gone.has(CHUNK));
        assert!(space.reserve(2 * CHUNK).is_err());
        thread::sleep(Duration::from_millis(150));
        assert!(space.reserve(2 * CHUNK).is_ok());
        assert!(!gone.has(CHUNK));
    }
}
