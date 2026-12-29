//! Files on their way from a browser. It sends a large one in parts, because a proxy in front of the server
//! may refuse a large request, and cut off one that takes long. The chunks go to the store as they come. What
//! belongs together is only in memory: after a restart the browser begins anew, and what was there is garbage.

use std::{
    collections::HashMap,
    io::{self, Read},
    iter, mem, ptr,
    sync::{Arc, Mutex, MutexGuard, TryLockError},
    time::{Duration, Instant},
};

use blake3::{Hash, Hasher};
use protocol::Refusal;

use crate::{
    Error, ROOM, Server,
    garbage::Sending,
    lock,
    space::{self, Reserved},
};

#[cfg(test)]
mod tests;

/// For how long after its last part an upload can go on. The line can be gone for a night.
const LIFE: Duration = Duration::from_secs(24 * 60 * 60);

/// So long after something was deleted, every file system says that its space is free. XFS, Btrfs and ZFS do
/// not know that at once.
const LATE: Duration = Duration::from_secs(60);

/// How many of them an account can have, those included that were done a moment ago.
const MOST: usize = 64;

/// The device, and what the browser calls the upload. So nobody can go on with that of somebody else.
type Key = (i64, u128);

#[derive(Default)]
pub struct Uploads(Mutex<HashMap<Key, Upload>>);

struct Upload {
    /// When the last part began or ended.
    last: Instant,
    file: Arc<Mutex<Partial>>,
}

/// What there is of a file.
#[derive(Default)]
pub(crate) struct Partial {
    /// In bytes. The next part begins there.
    pub arrived: u64,
    pub chunks: Vec<Hash>,
    pub hasher: Hasher,
    pub sending: Sending,
    /// It is in the journal. Whoever did not get the answer still hears that.
    pub is_done: bool,
}

impl Partial {
    /// The journal has it now, so nobody may give it up any more.
    pub(crate) fn finish(&mut self) {
        *self = Self {
            arrived: self.arrived,
            is_done: true,
            ..Self::default()
        };
    }
}

impl Upload {
    fn is_idle(&self, time: Duration) -> bool {
        self.last.elapsed() >= time && lock_now(&self.file).is_some()
    }
}

/// `None` while a part is on its way, however long that takes.
fn lock_now(file: &Mutex<Partial>) -> Option<MutexGuard<'_, Partial>> {
    match file.try_lock() {
        Ok(file) => Some(file),
        Err(TryLockError::Poisoned(file)) => Some(file.into_inner()),
        Err(TryLockError::WouldBlock) => None,
    }
}

impl Server {
    /// `work` goes on with the upload that `device` calls `name`, or with one that ends with it. No other part
    /// of the same one comes in meanwhile. After an error nothing stays of it, unless the file only cannot be
    /// where it should: then its user may choose another place.
    pub(crate) fn upload<T>(
        &self,
        device: i64,
        name: Option<u128>,
        work: impl FnOnce(&mut Partial) -> Result<T, Error>,
    ) -> Result<T, Error> {
        let key = name.map(|name| (device, name));
        let file = key.map_or_else(Arc::default, |key| self.find_upload(key));
        let is_known = || key.is_some_and(|key| self.is_known(key, &file));
        let result = {
            let mut partial = lock(&file);
            let result = work(&mut partial);
            if let Err(error) = &result
                && !matches!(error, Error::Changed | Error::Refused(Refusal::Op(_)))
            {
                self.give_up_after(error, &mut mem::take(&mut *partial).sending);
            }
            if self.quota.is_some() {
                // Visitors who never come back must not have the space of the others.
                partial.sending.reserved = None;
            }
            // Or after a slow part, it would look for a moment as if nobody had gone on with it for long.
            is_known();
            result
        };
        // Once more, because whoever has forgotten it meanwhile left the rest to this one.
        if !is_known() {
            self.give_up_upload(&file);
        }
        result
    }

    fn find_upload(&self, key: Key) -> Arc<Mutex<Partial>> {
        let mut oldest = None;
        let file = {
            let mut uploads = lock(&self.unfinished.0);
            if !uploads.contains_key(&key) && uploads.len() >= MOST {
                // One that is done is needed only by whoever did not get the answer.
                let age = |upload: &Upload| {
                    let is_done = lock_now(&upload.file)?.is_done;
                    Some((!is_done, upload.last))
                };
                let idle = uploads
                    .iter()
                    .filter_map(|(key, upload)| Some((age(upload)?, *key)));
                let first = idle.min().map(|(_, key)| key);
                oldest = first.and_then(|key| uploads.remove(&key));
            }
            let upload = uploads.entry(key).or_insert_with(|| Upload {
                last: Instant::now(),
                file: Arc::default(),
            });
            upload.last = Instant::now();
            upload.file.clone()
        };
        if let Some(oldest) = oldest {
            self.give_up_upload(&oldest.file);
        }
        file
    }

    /// Whether nobody has forgotten the upload. If so, its time begins anew.
    fn is_known(&self, key: Key, file: &Arc<Mutex<Partial>>) -> bool {
        let mut uploads = lock(&self.unfinished.0);
        let upload = uploads.get_mut(&key);
        let ours = upload.filter(|upload| Arc::ptr_eq(&upload.file, file));
        ours.map(|upload| upload.last = Instant::now()).is_some()
    }

    /// If a part is on its way, that one does it in the end.
    fn give_up_upload(&self, file: &Mutex<Partial>) {
        let left = lock_now(file).map(|mut file| mem::take(&mut *file));
        if let Some(mut left) = left
            && let Err(error) = self.give_up(&mut left.sending)
        {
            eprintln!("{error:?}");
        }
    }

    /// One that its user has stopped, or all of a device.
    pub(crate) fn forget_uploads(&self, device: i64, name: Option<u128>) {
        let is_it = |key: &Key| key.0 == device && name.is_none_or(|name| key.1 == name);
        self.forget_uploads_if(|key, _| is_it(key));
    }

    /// Those that nobody goes on with any more.
    pub(crate) fn forget_old_uploads(&self) {
        self.forget_uploads_if(|_, upload| upload.is_idle(LIFE));
    }

    fn forget_uploads_if(&self, is_over: impl Fn(&Key, &Upload) -> bool) {
        let over: Vec<_> = lock(&self.unfinished.0)
            .extract_if(|key, upload| is_over(key, upload))
            .collect();
        for (_, upload) in &over {
            self.give_up_upload(&upload.file);
        }
    }

    /// Does `work`, which reserves `bytes`. If the disk is too full for that, what was left behind of other
    /// files goes, in any account, and it is done once more: they must not keep out what somebody sends now.
    ///
    /// Whoever waits here may have the journal or an upload, so nothing below may wait for one of these.
    pub(crate) fn with_room<T>(
        &self,
        bytes: u64,
        mut work: impl FnMut() -> Result<T, Error>,
    ) -> Result<T, Error> {
        let result = work();
        if !result.as_ref().is_err_and(space::is_full) {
            return result;
        }
        let mut cleared = lock(&self.space.cleared);
        // What went for somebody else meanwhile may be enough for this too.
        let result = work();
        if !result.as_ref().is_err_and(space::is_full)
            || cleared.is_some_and(|time| time.elapsed() < LATE)
            || !self.forget_oldest(bytes)?
        {
            return result;
        }
        let result = work();
        let is_full = result.as_ref().is_err_and(space::is_full);
        *cleared = is_full.then(Instant::now);
        result
    }

    /// Forgets the uploads that nobody has gone on with for the longest time, as many as it takes for `bytes`
    /// more. None if all of them would not be enough, and then it says so.
    fn forget_oldest(&self, bytes: u64) -> Result<bool, Error> {
        let servers = self.space.servers();
        let others = servers.iter().map(|other| &**other);
        let others = others.filter(|other| !ptr::eq(*other, self));
        let mut idle = Vec::new();
        for server in iter::once(self).chain(others) {
            for (key, upload) in &*lock(&server.unfinished.0) {
                if upload.last.elapsed() < ROOM {
                    continue;
                }
                let size = lock_now(&upload.file).map_or(0, |file| file.sending.size());
                if size > 0 {
                    idle.push((upload.last, size, *key, server));
                }
            }
        }
        idle.sort_by_key(|(last, ..)| *last);
        let missing = match self.space.missing_for(bytes)? {
            // Only the system says that it is full.
            0 => bytes,
            missing => missing,
        };
        let mut freed = 0;
        let last = idle.iter().position(|(_, size, ..)| {
            freed += size;
            freed >= missing
        });
        let Some(last) = last else {
            return Ok(false);
        };
        for (_, _, key, server) in &idle[..=last] {
            // Unless somebody has gone on with it just now.
            server.forget_uploads_if(|other, upload| other == key && upload.is_idle(ROOM));
        }
        Ok(true)
    }

    /// Keeps space for a file of `len` bytes.
    pub(crate) fn reserve_file(&self, len: u64) -> Result<Reserved, Error> {
        self.with_room(space::of_file(len), || self.space.reserve_file(len))
    }

    /// Keeps space for the rest of a file of `size` bytes, if somebody knows that.
    pub(crate) fn make_room_for(
        &self,
        partial: &mut Partial,
        size: Option<u64>,
    ) -> Result<(), Error> {
        let sending = &mut partial.sending;
        if sending.held.is_none() {
            *sending = self.begin(size)?;
        } else if let Some(size) = size {
            let rest = size.saturating_sub(partial.arrived);
            if sending.reserved.as_ref().is_none_or(|it| !it.has(rest)) {
                sending.reserved = None;
                sending.reserved = Some(self.reserve_file(rest)?);
            }
        }
        if let Some(reserved) = &sending.reserved {
            reserved.end_after(ROOM);
        }
        Ok(())
    }

    /// Stores what `body` has of a file, which has `size` bytes in the end if somebody knows that. `check`
    /// says before every chunk whether to go on. The inner error is that of `body`, and what came before it
    /// counts.
    pub(crate) fn receive(
        &self,
        partial: &mut Partial,
        body: impl Read,
        size: Option<u64>,
        check: impl Fn() -> Result<(), Error>,
    ) -> Result<io::Result<()>, Error> {
        let rest = size.map_or(u64::MAX, |size| size.saturating_sub(partial.arrived));
        for chunk in storage::chunks_of_part(body.take(rest)) {
            let (chunk, is_whole) = match chunk {
                Ok(chunk) => chunk,
                Err(error) => return Ok(Err(error)),
            };
            let len = u64::try_from(chunk.len()).unwrap_or(u64::MAX);
            let arrived = partial.arrived + len;
            let is_last = size.is_none_or(|size| size == arrived);
            if !is_whole && !is_last {
                // The next part begins with it, or nobody could cut the file like the other devices do.
                break;
            }
            check()?;
            let hash = self.put(&chunk, &mut partial.sending)?;
            partial.hasher.update(&chunk);
            partial.chunks.push(hash);
            partial.arrived = arrived;
            if let Some(reserved) = &partial.sending.reserved {
                reserved.end_after(ROOM);
            }
        }
        Ok(Ok(()))
    }
}
