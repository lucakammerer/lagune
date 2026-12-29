//! Removes the chunks that no version of any file has, for example those of an upload that was given
//! up, and those of old versions if they may go. Devices go on meanwhile, so what is garbage now can be
//! needed at any moment.

use std::{
    collections::{HashMap, HashSet},
    io, mem,
    sync::{Arc, Mutex, Weak},
};

use blake3::Hash;
use protocol::Batch;
use rusqlite::Connection;

use crate::{
    Error, Server, hashes, history, lock,
    space::{self, Reserved},
};

#[cfg(test)]
mod tests;

/// In seconds.
const DAY: i64 = 24 * 60 * 60;

/// How long garbage stays after the first collection that found it, in seconds. An upload over a slow
/// line can take days, and a journal that was lost can come back.
const KEPT: i64 = 30 * DAY;

/// Whoever needs the journal too locks that one first.
#[derive(Default)]
pub struct Uses {
    /// What the requests under way rely on, as long as somebody has the other end.
    held: Vec<Weak<Mutex<Holding>>>,
    /// What the collection is about to remove.
    doomed: HashSet<Hash>,
    /// The same for [`Server::give_up`]. Not in one set: whoever puts a chunk in there has not looked yet
    /// whether a version needs it, and the other one must not remove it before that. With how much of the
    /// disk each of them needs.
    given_up: HashMap<Hash, u64>,
}

/// Chunks that are not removed before this is gone.
pub(crate) type Held = Arc<Mutex<Holding>>;

#[derive(Default)]
pub(crate) struct Holding {
    chunks: Vec<Hash>,
    /// Those that came with an upload that has failed since. If this one fails too, they are to go with it.
    left: Vec<(Hash, u64)>,
}

/// A file on its way to the server.
#[derive(Default)]
pub(crate) struct Sending {
    /// Only from a browser. A device can be gone for days between two chunks, and hears in the end what is
    /// missing.
    pub held: Option<Held>,
    /// Space for the rest of it, if somebody knows how much that is.
    pub reserved: Option<Reserved>,
    /// What was not there before, and how much of the disk each of them needs.
    pub new: Vec<(Hash, u64)>,
}

impl Sending {
    /// How much of the disk is free again without it, if nobody else needs any of it.
    pub(crate) fn size(&self) -> u64 {
        let left = self.held.as_ref().map(|held| lock(held).left.clone());
        let chunks = self.new.iter().chain(left.iter().flatten());
        chunks.map(|(_, len)| len).sum()
    }
}

impl Server {
    /// Removes what has been garbage for [`KEPT`]. A version of a file is none, unless it was replaced or
    /// deleted at least `days` ago. `now` is in seconds since 1970. If the clock is wrong, devices may
    /// have to send something again, but nothing else is lost before it has been wrong for that long.
    pub fn collect(&self, now: i64, days: Option<u32>) -> Result<(), Error> {
        self.forget_old_uploads();
        let chunks = self.store.list()?;
        for chunk in self.condemn(chunks, now, days)? {
            self.remove(&chunk, |uses| uses.doomed.remove(&chunk))?;
        }
        Ok(())
    }

    /// As long as somebody has the result, the chunks of the batch are not removed. Any that are gone
    /// already are missing when they are read after this.
    pub(crate) fn hold(&self, batch: &Batch) -> Held {
        let held = Held::default();
        {
            let mut uses = lock(&self.uses);
            uses.held.retain(|held| held.strong_count() > 0);
            uses.held.push(Arc::downgrade(&held));
        }
        self.hold_too(&held, batch.iter().flat_map(|(_, chunks)| chunks));
        held
    }

    /// Adds more to the result of [`Self::hold`].
    pub(crate) fn hold_too<'a>(&self, held: &Held, chunks: impl Iterator<Item = &'a Hash>) {
        // In this order everywhere.
        let mut uses = lock(&self.uses);
        let mut held = lock(held);
        for chunk in chunks {
            uses.doomed.remove(chunk);
            if let Some(len) = uses.given_up.remove(chunk) {
                held.left.push((*chunk, len));
            }
            held.chunks.push(*chunk);
        }
    }

    /// Removes at once what came with an upload that failed, or it would take the space of others for
    /// [`KEPT`]. What anybody else needs stays.
    ///
    /// Whoever adds a version holds its chunks until it is in the journal. If they began that before
    /// `mark`, it finds them held, or the version is there when `spare` looks. If they began it later, the
    /// chunk is not marked any more, and `remove` leaves it alone or was faster, so they find it missing.
    pub(crate) fn give_up(&self, sending: &mut Sending) -> Result<(), Error> {
        let marked = self.mark(mem::take(sending));
        for (chunk, len) in self.spare(marked)? {
            if self.remove(&chunk, |uses| uses.given_up.remove(&chunk).is_some())?
                && let Some(quota) = &self.quota
            {
                quota.give_back(len);
            }
        }
        Ok(())
    }

    /// [`Self::give_up`] if `error` says that nothing in the journal needs it. After one of the database
    /// that is not sure before the next start, so then the collection does it later.
    pub(crate) fn give_up_after(&self, error: &Error, sending: &mut Sending) {
        if matches!(error, Error::Database(_)) && !space::is_full(error) {
            return;
        }
        if let Err(error) = self.give_up(sending) {
            eprintln!("{error:?}");
        }
    }

    /// The first step of [`Self::give_up`]: without what somebody else removes, or holds. They get it with
    /// the duty to remove it if they fail.
    fn mark(&self, sending: Sending) -> Vec<(Hash, u64)> {
        let Sending { held, new, .. } = sending;
        let mut chunks: HashMap<_, _> = new.into_iter().collect();
        let mut uses = lock(&self.uses);
        if let Some(held) = held {
            chunks.extend(mem::take(&mut lock(&held).left));
        }
        for holding in uses.held.iter().filter_map(Weak::upgrade) {
            let mut holding = lock(&holding);
            let Holding { chunks: held, left } = &mut *holding;
            let held = held.iter().collect::<HashSet<_>>().into_iter();
            left.extend(held.filter_map(|chunk| chunks.remove_entry(chunk)));
        }
        chunks.retain(|chunk, len| {
            !uses.doomed.contains(chunk) && uses.given_up.insert(*chunk, *len).is_none()
        });
        chunks.into_iter().collect()
    }

    /// The second one: without what is in a version by now.
    fn spare(&self, mut marked: Vec<(Hash, u64)>) -> Result<Vec<(Hash, u64)>, Error> {
        if marked.is_empty() {
            return Ok(marked);
        }
        let mut unused: HashSet<_> = marked.iter().map(|(chunk, _)| *chunk).collect();
        self.read_history(|database| {
            Ok(for_each_content(database, |_, chunks| {
                for chunk in hashes(chunks) {
                    unused.remove(&chunk);
                }
            })?)
        })?;
        let mut uses = lock(&self.uses);
        marked.retain(|(chunk, _)| {
            let is_unused = unused.contains(chunk);
            if !is_unused {
                uses.given_up.remove(chunk);
            }
            is_unused
        });
        Ok(marked)
    }

    /// Which of these chunks have been garbage for long enough. Notes since when the others are.
    fn condemn(
        &self,
        mut garbage: HashSet<Hash>,
        now: i64,
        days: Option<u32>,
    ) -> Result<Vec<Hash>, Error> {
        // Until this is done, no request can add a version.
        let mut journal = lock(&self.journal);
        let transaction = journal.database.transaction()?;
        if has_lost_chunks(&transaction)? {
            return Err(io::Error::other("the journal has a version without chunks").into());
        }
        let needed = match days {
            Some(days) => Some(history::since(&transaction, now - i64::from(days) * DAY)?),
            None => None,
        };
        for_each_content(&transaction, |content, chunks| {
            if needed.as_ref().is_none_or(|it| it.contains(&content)) {
                for chunk in hashes(chunks) {
                    garbage.remove(&chunk);
                }
            }
        })?;
        let mut uses = lock(&self.uses);
        for chunk in uses.all_held() {
            garbage.remove(&chunk);
        }

        let mut doomed = Vec::new();
        for (chunk, since) in known(&transaction)? {
            let is_garbage = garbage.remove(&chunk);
            let is_old = now.saturating_sub(since) >= KEPT;
            if is_garbage && is_old {
                doomed.push(chunk);
            }
            // If a device sends it again, its time begins anew.
            if !is_garbage || is_old {
                transaction
                    .prepare_cached("DELETE FROM garbage WHERE chunk = ?1")?
                    .execute([chunk.as_bytes()])?;
            }
        }
        for chunk in garbage {
            transaction
                .prepare_cached("INSERT INTO garbage VALUES (?1, ?2)")?
                .execute((chunk.as_bytes(), now))?;
        }
        uses.doomed = doomed.iter().copied().collect();
        // Nobody can restore a version without all of its chunks, so it is gone from now on.
        let mut gone = Vec::new();
        for_each_content(&transaction, |content, chunks| {
            if hashes(chunks).any(|chunk| uses.doomed.contains(&chunk)) {
                gone.push(content);
            }
        })?;
        for content in gone {
            for note in [
                "DELETE FROM contents WHERE content = ?1",
                // Already there if somebody made it again on an older server, which has no such table.
                "INSERT INTO gone VALUES (?1) ON CONFLICT DO NOTHING",
            ] {
                transaction.prepare_cached(note)?.execute([content])?;
            }
        }
        transaction.commit()?;
        Ok(doomed)
    }

    /// Unless a request has needed the chunk since it was in the set from which `take` takes it. Whether it
    /// is gone now.
    fn remove(&self, chunk: &Hash, take: impl FnOnce(&mut Uses) -> bool) -> Result<bool, Error> {
        // Whoever needs it next has to wait until it is gone, and then finds it missing.
        let mut uses = lock(&self.uses);
        let may_go = take(&mut uses);
        if may_go {
            // It can be in both.
            uses.doomed.remove(chunk);
            uses.given_up.remove(chunk);
            match self.store.remove(chunk) {
                // The other one was faster.
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                result => result?,
            }
        }
        Ok(may_go)
    }
}

impl Uses {
    fn all_held(&self) -> HashSet<Hash> {
        let held = self.held.iter().filter_map(Weak::upgrade);
        held.flat_map(|held| lock(&held).chunks.clone()).collect()
    }
}

/// SQLite does not notice every damaged page. If the row of a content is lost, its chunks would look like
/// garbage, although the journal still has the version. What is gone has none any more.
pub fn has_lost_chunks(database: &Connection) -> rusqlite::Result<bool> {
    let lost = "SELECT 1 FROM journal WHERE content IS NOT NULL AND NOT EXISTS
                (SELECT 1 FROM contents WHERE contents.content = journal.content)
                AND NOT EXISTS (SELECT 1 FROM gone WHERE gone.content = journal.content)";
    database.prepare(lost)?.exists(())
}

/// Every content that is not gone, and its chunks as for [`hashes`].
fn for_each_content(
    database: &Connection,
    mut each: impl FnMut([u8; 32], &[u8]),
) -> rusqlite::Result<()> {
    let mut contents = database.prepare("SELECT content, chunks FROM contents")?;
    let mut rows = contents.query(())?;
    while let Some(row) = rows.next()? {
        each(row.get(0)?, row.get_ref(1)?.as_blob()?);
    }
    Ok(())
}

/// All garbage has as much time again as if the next collection were the first one.
pub fn forget(database: &Connection) -> rusqlite::Result<usize> {
    database.execute("DELETE FROM garbage", ())
}

/// What the last collection noted.
fn known(database: &Connection) -> rusqlite::Result<Vec<(Hash, i64)>> {
    let mut known = database.prepare("SELECT chunk, since FROM garbage")?;
    let known = known.query_map((), |row| Ok((Hash::from_bytes(row.get(0)?), row.get(1)?)))?;
    known.collect()
}
