//! The server: what every device has to know, in the order in which it happened.

mod accounts;
mod changes;
mod connection;
mod demo;
mod garbage;
mod history;
mod network;
mod places;
mod second_factor;
mod shares;
mod sign_ins;
mod space;
mod trash;
mod uploads;
mod web;

use std::{
    collections::HashMap,
    io::{self, ErrorKind},
    iter, mem,
    path::Path,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::Duration,
};

use blake3::{Hash, Hasher};
use engine::{Content, FileId, Kind, Op, Tree, is_never_synced};
use protocol::{Batch, Cursor, Deleted, RESTORED, Refusal, Version, encode};
use rusqlite::{Connection, OptionalExtension, Row, types::Type};
use storage::Store;
use tokio::sync::Semaphore;

use changes::Now;
use demo::Quota;
use garbage::{Sending, Uses};
use history::{History, seconds};
use space::Reserved;
use uploads::Uploads;

pub use accounts::{Accounts, SHORTEST_PASSWORD};
pub use demo::{Limit, Limits};
pub use network::{serve, serve_site, serve_the_internet};
pub use sign_ins::believe;
pub use space::Space;

/// Asks what happened since the device had seen the journal up to `cursor`.
pub struct Request {
    /// From [`Accounts::enter`], never from the device itself.
    pub device: i64,
    /// Higher than that of every earlier request of this device.
    pub number: i64,
    pub cursor: Cursor,
    /// What the server should do before.
    pub batch: Batch,
}

/// Unless it is [`Error::Database`], nothing of the request was done, but its number counts. After
/// that one, the next answer shows whether it was.
#[derive(Debug)]
pub enum Error {
    Refused(Refusal),
    Storage(io::Error),
    Database(rusqlite::Error),
    /// Another device has changed what a browser was about to undo, and its user did not see that.
    Changed,
    /// Something else has the place by now. This is where.
    Taken(String),
    /// The server has let the contents of so many files go.
    Gone(usize),
    /// Only for visitors of the demo.
    Demo(Limit),
    /// So much is on its way to others that there is no memory for one more answer.
    Busy,
    /// The password is right, but the account has a second factor, and there was no code.
    CodeNeeded,
    /// Whoever asks says something that no version of the program has ever said.
    NotUnderstood,
}

impl From<Refusal> for Error {
    fn from(refusal: Refusal) -> Self {
        Self::Refused(refusal)
    }
}

impl From<io::Error> for Error {
    fn from(error: io::Error) -> Self {
        Self::Storage(error)
    }
}

impl From<rusqlite::Error> for Error {
    fn from(error: rusqlite::Error) -> Self {
        Self::Database(error)
    }
}

/// The files of one account. While one device waits for the disk, others can use it.
pub struct Server {
    /// For what looks through the whole journal, which takes a while. The devices go on meanwhile.
    history: Mutex<Connection>,
    /// For a few entries of the journal, so that nobody waits for [`Server::history`].
    details: Mutex<Connection>,
    // Closed before the store, whose lock is also that of the journal.
    journal: Mutex<Journal>,
    uses: Mutex<Uses>,
    pub store: Store,
    /// See [`network::wait_for_place`].
    places: Arc<Semaphore>,
    /// See [`web`].
    uploads: Arc<Semaphore>,
    downloads: Arc<Semaphore>,
    /// Memory for lists for devices, for those for browsers and for chunks, so that none of them waits for
    /// the others. See [`network::ANSWERS_OF_ONE`].
    answers: Arc<Semaphore>,
    lists: Arc<Semaphore>,
    chunks_on_their_way: Arc<Semaphore>,
    /// One, for making a list of which nobody knows before how long it is. It ends before the list is sent.
    turn: Arc<Semaphore>,
    /// What each device is sending.
    sent: Mutex<HashMap<i64, Arc<Mutex<Sending>>>>,
    /// What browsers are sending in parts.
    unfinished: Uploads,
    space: Arc<Space>,
    /// Only for a visitor of the demo.
    quota: Option<Arc<Quota>>,
}

struct Journal {
    database: Connection,
    /// As in [`Server`].
    quota: Option<Arc<Quota>>,
    /// What the whole journal leads to, see [`replay`]. `None` if a request failed halfway, because
    /// then only the database knows what is true.
    current: Option<(Tree, Vec<Cursor>)>,
}

const TABLES: &str = "
    BEGIN;
    CREATE TABLE IF NOT EXISTS journal (
        entry INTEGER PRIMARY KEY,
        device INTEGER NOT NULL,
        op TEXT NOT NULL,
        id BLOB NOT NULL,
        parent BLOB,
        name TEXT,
        content BLOB,
        -- In seconds since 1970. Only for users, because clocks can be wrong. NULL in entries that are
        -- older than this column.
        time INTEGER
    ) STRICT;
    -- What happened to one file.
    CREATE INDEX IF NOT EXISTS journal_by_id ON journal (id);
    -- The hashes of the chunks of every content that is not gone, one after the other.
    CREATE TABLE IF NOT EXISTS contents (
        content BLOB PRIMARY KEY,
        chunks BLOB NOT NULL,
        -- In bytes. NULL in rows that are older than this column.
        size INTEGER
    ) STRICT, WITHOUT ROWID;
    -- What was in there until its last version was gone. What is in the journal but in neither is lost.
    CREATE TABLE IF NOT EXISTS gone (
        content BLOB PRIMARY KEY
    ) STRICT, WITHOUT ROWID;
    -- The highest number of a request from each device.
    CREATE TABLE IF NOT EXISTS devices (
        device INTEGER PRIMARY KEY,
        latest INTEGER NOT NULL
    ) STRICT;
    -- The chunks that no content needed in the last collection, nor got since, and the time of the first
    -- one that found that, in seconds since 1970.
    CREATE TABLE IF NOT EXISTS garbage (
        chunk BLOB PRIMARY KEY,
        since INTEGER NOT NULL
    ) STRICT, WITHOUT ROWID;
    -- The first entry of everything that a browser has deleted at once. The others are right after it.
    CREATE TABLE IF NOT EXISTS deletions (
        first INTEGER PRIMARY KEY
    ) STRICT;
    -- The entries that undo a deletion, and the last one before it about the same file or folder. Only for
    -- users, who see it as if it had never been deleted.
    CREATE TABLE IF NOT EXISTS undone (
        entry INTEGER PRIMARY KEY,
        origin INTEGER NOT NULL
    ) STRICT;
    CREATE INDEX IF NOT EXISTS undone_by_origin ON undone (origin);
    COMMIT;
";

/// For how long after its last word a device keeps the space for the rest of a file.
const ROOM: Duration = Duration::from_secs(15 * 60);

impl Server {
    /// The folder has to exist. The chunks are in it too, and their lock is also that of the journal.
    pub fn open(folder: &Path) -> Result<Self, Error> {
        Self::open_with(folder, Arc::default(), None)
    }

    fn open_with(
        folder: &Path,
        space: Arc<Space>,
        quota: Option<Arc<Quota>>,
    ) -> Result<Self, Error> {
        let store = Store::open(folder)?;
        let database = open_database(folder, "journal.sqlite", TABLES)?;
        if database.prepare("SELECT time FROM journal").is_err() {
            database.execute_batch("ALTER TABLE journal ADD COLUMN time INTEGER")?;
        }
        if database.prepare("SELECT size FROM contents").is_err() {
            database.execute_batch("ALTER TABLE contents ADD COLUMN size INTEGER")?;
        }
        let current = Some(replay(&database, |_, _, _| {})?);
        let journal = Mutex::new(Journal {
            database,
            quota: quota.clone(),
            current,
        });
        Ok(Self {
            history: Mutex::new(open_to_read(folder)?),
            details: Mutex::new(open_to_read(folder)?),
            journal,
            uses: Mutex::default(),
            store,
            places: Arc::new(Semaphore::new(network::PLACES)),
            uploads: Arc::new(Semaphore::new(web::UPLOADS_OF_ONE)),
            downloads: Arc::new(Semaphore::new(web::DOWNLOADS_OF_ONE)),
            answers: places::memory(network::ANSWERS_OF_ONE),
            lists: places::memory(network::ANSWERS_OF_ONE),
            chunks_on_their_way: places::memory(network::CHUNKS_OF_ONE),
            turn: Arc::new(Semaphore::new(1)),
            sent: Mutex::default(),
            unfinished: Uploads::default(),
            space,
            quota,
        })
    }

    /// For a small journal beside hundreds of others: less in memory, and a shorter WAL on the disk.
    fn save_memory(&self) -> Result<(), Error> {
        let journal = lock(&self.journal);
        let others = [&self.history, &self.details].map(lock);
        for database in others.iter().map(|it| &**it).chain([&journal.database]) {
            // In KB if it is negative.
            database.pragma_update(None, "cache_size", -100)?;
        }
        // In pages. This one answers with the new number.
        let shorter = "PRAGMA wal_autocheckpoint = 64";
        Ok(journal.database.query_row(shorter, (), |_| Ok(()))?)
    }

    /// For a file of `len` bytes from a browser, if somebody knows that. Nobody else gets its space
    /// meanwhile.
    fn begin(&self, len: Option<u64>) -> Result<Sending, Error> {
        if let (Some(quota), Some(len)) = (&self.quota, len) {
            quota.check(len)?;
        }
        Ok(Sending {
            held: Some(self.hold(&Batch::new())),
            reserved: len.map(|len| self.reserve_file(len)).transpose()?,
            new: Vec::new(),
        })
    }

    /// Keeps a chunk like [`Store::put`], but not if too little space would be left for others. One that is
    /// there already needs none.
    fn put(&self, bytes: &[u8], sending: &mut Sending) -> Result<Hash, Error> {
        let len = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
        self.with_room(len, || self.try_to_put(bytes, sending))
    }

    fn try_to_put(&self, bytes: &[u8], sending: &mut Sending) -> Result<Hash, Error> {
        let hash = blake3::hash(bytes);
        if let Some(held) = &sending.held {
            self.hold_too(held, iter::once(&hash));
        }
        let len = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
        match self.store.secure(&hash) {
            Ok(_) => {
                if let Some(reserved) = &sending.reserved {
                    reserved.use_up(len);
                }
                return Ok(hash);
            }
            Err(error) if is_missing(&error) => {}
            Err(error) => return Err(error.into()),
        }
        let reserved = sending.reserved.as_ref().filter(|it| it.has(len));
        let _reserved = match reserved {
            Some(_) => None,
            None => Some(self.space.reserve(len)?),
        };
        // A small file needs a whole block too.
        let blocks = len.next_multiple_of(space::BLOCK);
        if let Some(quota) = &self.quota {
            quota.take(blocks)?;
        }
        if let Err(error) = self.store.put(bytes) {
            if let Some(quota) = &self.quota {
                quota.give_back(blocks);
            }
            let error = Error::from(error);
            return Err(match space::is_full(&error) {
                true => Refusal::Full.into(),
                false => error,
            });
        }
        sending.new.push((hash, blocks));
        if let Some(reserved) = reserved {
            reserved.use_up(len);
        }
        Ok(hash)
    }

    fn sent(&self, device: i64) -> Arc<Mutex<Sending>> {
        lock(&self.sent).entry(device).or_default().clone()
    }

    /// Keeps space for the chunks that the device is about to send, `len` bytes together.
    fn make_room(&self, device: i64, len: u64) -> Result<(), Error> {
        let result = {
            let sent = self.sent(device);
            let mut sent = lock(&sent);
            // What it has asked for before.
            sent.reserved = None;
            self.reserve_file(len).map(|reserved| {
                reserved.end_after(ROOM);
                sent.reserved = Some(reserved);
            })
        };
        self.unless_full(device, result)
    }

    /// [`Self::put`] for a device.
    fn put_one(&self, device: i64, bytes: &[u8]) -> Result<Hash, Error> {
        let result = {
            let sent = self.sent(device);
            let mut sent = lock(&sent);
            let result = self.put(bytes, &mut sent);
            if let Some(reserved) = &sent.reserved {
                reserved.end_after(ROOM);
            }
            result
        };
        self.unless_full(device, result)
    }

    /// If there is no space for a file, the device goes on with others. They need what is there of it.
    fn unless_full<T>(&self, device: i64, result: Result<T, Error>) -> Result<T, Error> {
        if let Err(error @ Error::Refused(Refusal::Full)) = &result {
            let sent = self.sent(device);
            let mut sent = mem::take(&mut *lock(&sent));
            self.give_up_after(error, &mut sent);
        }
        result
    }

    /// Space for what the journal says about new contents. Everything else is small, and whoever deletes
    /// or renames something may be about to tidy up.
    fn reserve(&self, batch: &Batch) -> Result<Option<Reserved>, Error> {
        // Nobody has to be able to tidy up in the demo.
        let is_demo = self.quota.is_some();
        let large = batch
            .iter()
            .filter(|(op, _)| is_demo || op.content().is_some());
        let bytes: usize = large
            .map(|(_, chunks)| 1024 + chunks.len() * blake3::OUT_LEN)
            .sum();
        let bytes = u64::try_from(bytes).unwrap_or(u64::MAX);
        (bytes > 0)
            .then(|| self.with_room(bytes, || self.space.reserve(bytes)))
            .transpose()
    }

    /// Everything that happened after the cursor of the request, and which device did it.
    ///
    /// Applies the batch first, unless the device has not seen the whole journal: it may be about to
    /// undo what it does not know. Nor if a later request was faster, even one that was refused: the
    /// device gave up on this one, and its user may have taken the change back.
    pub fn handle(&self, request: &Request) -> Result<Vec<(i64, Op)>, Error> {
        self.accept(request)?;
        lock(&self.journal).after(request.cursor)
    }

    /// The first half of that.
    fn accept(&self, request: &Request) -> Result<(), Error> {
        // Until the journal names them, only this keeps the chunks from being collected.
        let held = self.hold(&request.batch);
        let result = self.verify_and_apply(request);
        drop(held);
        if result.is_ok() && !request.batch.is_empty() {
            // It has sent all of it. The next one is another file.
            lock(&self.sent).remove(&request.device);
        }
        self.unless_full(request.device, result)
    }

    fn verify_and_apply(&self, request: &Request) -> Result<(), Error> {
        // This can take minutes, so others must not wait for it.
        let verified = self.verify(&request.batch, request.device, request.number);
        if verified.is_ok() && !request.batch.is_empty() {
            // All of it is there, and what is left of its space is for the journal.
            lock(&self.sent(request.device)).reserved = None;
        }
        // Before anybody has to wait for the journal, because much may have to go for it.
        let verified = verified.and_then(|sizes| Ok((sizes, self.reserve(&request.batch)?)));
        let mut journal = lock(&self.journal);
        let result = verified
            .and_then(|(sizes, _reserved)| journal.apply(request, &sizes, Note::Nothing));
        if result.is_err() {
            // What failed took the number back with it.
            is_latest(&journal.database, request.device, request.number)?;
        }
        if matches!(result, Err(Error::Refused(Refusal::Ahead))) {
            // This journal is an old one, so what it noted may have been needed since.
            garbage::forget(&journal.database)?;
        }
        result
    }

    /// The second half, as a device gets it. For a new one that is the whole journal, so it is never there in
    /// another form too.
    fn tell_after(&self, cursor: Cursor) -> Result<Vec<u8>, Error> {
        let journal = lock(&self.journal);
        let database = &journal.database;
        let sql = "SELECT count(*) FROM journal WHERE entry > ?1";
        let count: i64 = database.query_row(sql, [cursor.seen], |row| row.get(0))?;
        // A list begins with its length.
        let mut answer = encode(&Ok::<_, Refusal>(count.unsigned_abs()));
        let mut entries = database.prepare_cached(AFTER)?;
        for entry in entries.query_map([cursor.seen], read)? {
            answer.extend(encode(&entry?));
        }
        Ok(answer)
    }

    /// How long [`Server::tell_after`] is at most, in bytes. All of an entry but its name needs up to 84.
    fn size_after(&self, cursor: Cursor) -> Result<usize, Error> {
        let size: i64 = lock(&self.details)
            .prepare_cached(
                "SELECT 90 * count(*) + coalesce(sum(octet_length(name)), 0) FROM journal
                 WHERE entry > ?1",
            )?
            .query_row([cursor.seen], |row| row.get(0))?;
        Ok(usize::try_from(size).unwrap_or(usize::MAX))
    }

    /// The journal stays as it is for `read`, but not for anybody else.
    fn read_history<T>(
        &self,
        read: impl FnOnce(&Connection) -> Result<T, Error>,
    ) -> Result<T, Error> {
        let mut database = lock(&self.history);
        let unchanged = database.transaction()?;
        read(&unchanged)
    }

    /// Every version of what is or was at `path`, unless it is gone, the newest first. The names in it
    /// are separated by `/`.
    pub fn versions(&self, path: &str) -> Result<Vec<Version>, Error> {
        let history = self.read_history(|database| History::read(database, path))?;
        Ok(history.versions.into_iter().map(|(it, _)| it).collect())
    }

    /// Every file that is not there any more but can be restored, the one that was deleted last first.
    pub fn deleted(&self) -> Result<Vec<Deleted>, Error> {
        let deletions = self.read_history(|database| trash::deletions(database, usize::MAX))?;
        Ok(deletions.files.into_iter().map(|(file, ..)| file).collect())
    }

    /// Brings one of [`Server::versions`] back to `path`. To the devices this is like a change by
    /// another one, and what it replaces is one of the versions from then on.
    pub fn restore(&self, device: i64, path: &str, version: i64) -> Result<(), Error> {
        self.restore_unless_changed(device, path, version, None)
    }

    /// The same, but [`Error::Changed`] if there is a file at `path` that another device has changed since
    /// `seen`, or that got there with one of the folders above it. Where nothing is any more, nothing is
    /// replaced.
    pub(crate) fn restore_unless_changed(
        &self,
        device: i64,
        path: &str,
        version: i64,
        seen: Option<Cursor>,
    ) -> Result<(), Error> {
        loop {
            let history = self.read_history(|database| History::read(database, path))?;
            let cursor = history.cursor;
            let mut batch = Batch::new();
            for op in history.restore(path, version)? {
                let chunks = match op.content() {
                    // It can have gone since it was found.
                    Some(content) => self
                        .chunks(content)?
                        .ok_or(Refusal::Op(engine::Error::NotFound))?,
                    None => Vec::new(),
                };
                batch.push((op, chunks));
            }
            if batch.is_empty() {
                return Ok(());
            }
            // As in `handle`. Only a revocation stops it.
            let _held = self.hold(&batch);
            let sizes = self.verify(&batch, device, i64::MAX)?;
            let mut journal = lock(&self.journal);
            if is_retired(&journal.database, device)? {
                return Err(Refusal::Denied.into());
            }
            let ops: Vec<_> = batch.iter().map(|(op, _)| op.clone()).collect();
            if let Some(seen) = seen {
                // If this is not what `history` was read from, `answer` does nothing.
                let now = journal.now()?;
                let replaced = ops.iter().filter(|op| matches!(op, Op::Edit { .. }));
                // A path is not an id: with another name of a folder, another file is there.
                let parent = |id: &FileId| now.tree.get(*id).map(|node| node.parent);
                let with_folders = |op: &Op| iter::successors(Some(op.id()), parent);
                let ids: Vec<_> = replaced.flat_map(with_folders).collect();
                now.is_seen(&ids, seen, device)?;
            }
            let request = Request {
                device: RESTORED,
                number: 0,
                cursor,
                batch,
            };
            let entries = journal.answer(&request, &sizes)?;
            // Otherwise somebody was faster, and another file may be there by now.
            if entries.into_iter().map(|(_, op)| op).eq(ops) {
                return Ok(());
            }
        }
    }

    /// From now on this device changes nothing, not even with a request that is under way.
    fn retire(&self, device: i64) -> rusqlite::Result<bool> {
        lock(&self.sent).remove(&device);
        let result = is_latest(&lock(&self.journal).database, device, i64::MAX);
        self.forget_uploads(device, None);
        result
    }

    /// The chunks of a content, in order. `None` if no file ever had it, or if it is gone.
    pub fn chunks(&self, content: Content) -> Result<Option<Vec<Hash>>, Error> {
        let chunks: Option<Vec<u8>> = lock(&self.journal)
            .database
            .prepare_cached("SELECT chunks FROM contents WHERE content = ?1")?
            .query_row([content.0], |row| row.get(0))
            .optional()?;
        Ok(chunks.map(|chunks| hashes(&chunks).collect()))
    }

    /// How long it is in bytes, unless it is from before that was noted.
    fn size(&self, content: Content) -> Result<Option<u64>, Error> {
        let size: Option<Option<i64>> = lock(&self.details)
            .prepare_cached("SELECT size FROM contents WHERE content = ?1")?
            .query_row([content.0], |row| row.get(0))
            .optional()?;
        Ok(size.flatten().map(i64::unsigned_abs))
    }

    /// How everything is now, and the end of the journal. The copy costs nothing, and nobody waits while
    /// it is read.
    fn look(&self) -> Result<(Tree, Cursor), Error> {
        let mut journal = lock(&self.journal);
        let now = journal.now()?;
        Ok((now.tree.clone(), now.end()))
    }

    /// Reads all chunks of the batch, because what the journal names must be there.
    ///
    /// Stops if a later request was faster or the device was revoked, because then the journal does not
    /// take the batch. This could go on for hours otherwise: a file can name the same chunk any number
    /// of times.
    ///
    /// Returns how large the files are, in the order of the batch.
    fn verify(&self, batch: &Batch, device: i64, number: i64) -> Result<Vec<Option<u64>>, Error> {
        let mut missing = Vec::new();
        let mut sizes = Vec::new();
        for (op, chunks) in batch {
            let Some(Content(content)) = op.content() else {
                continue;
            };
            let mut hasher = Hasher::new();
            for hash in chunks {
                if is_overtaken(&lock(&self.journal).database, device, number)? {
                    return Ok(sizes);
                }
                match self.store.secure(hash) {
                    Ok(bytes) => {
                        hasher.update(&bytes);
                    }
                    Err(error) if is_missing(&error) => missing.push(*hash),
                    Err(error) => return Err(error.into()),
                }
            }
            if missing.is_empty() && hasher.finalize() != content {
                return Err(Refusal::WrongContent.into());
            }
            sizes.push(Some(hasher.count()));
        }
        if missing.is_empty() {
            Ok(sizes)
        } else {
            Err(Refusal::Missing(missing).into())
        }
    }
}

impl Journal {
    /// What the whole journal leads to.
    fn now(&mut self) -> Result<Now<'_>, Error> {
        let current = match self.current.take() {
            Some(current) => current,
            None => replay(&self.database, |_, _, _| {})?,
        };
        let (tree, cursors) = self.current.insert(current);
        Ok(Now {
            tree,
            cursors,
            database: &self.database,
        })
    }

    fn answer(
        &mut self,
        request: &Request,
        sizes: &[Option<u64>],
    ) -> Result<Vec<(i64, Op)>, Error> {
        self.apply(request, sizes, Note::Nothing)?;
        self.after(request.cursor)
    }

    fn after(&self, cursor: Cursor) -> Result<Vec<(i64, Op)>, Error> {
        let mut entries = self.database.prepare_cached(AFTER)?;
        let entries = entries.query_map([cursor.seen], read)?;
        Ok(entries.collect::<Result<_, _>>()?)
    }

    /// `sizes` is from [`Server::verify`]. A visitor of the demo may undo a deletion when they may do nothing
    /// else.
    fn apply(
        &mut self,
        request: &Request,
        sizes: &[Option<u64>],
        note: Note,
    ) -> Result<(), Error> {
        let Some(quota) = self.quota.clone() else {
            return self.write(request, sizes, note);
        };
        if !request.batch.is_empty() {
            let is_undo = matches!(note, Note::Undo(_));
            quota.take_entries(request.cursor.seen, request.batch.len(), is_undo)?;
        }
        let result = self.write(request, sizes, note);
        // Also if it failed, or what was taken for it would be gone.
        quota.measure(self.now()?.end().seen);
        result
    }

    fn write(
        &mut self,
        request: &Request,
        sizes: &[Option<u64>],
        note: Note,
    ) -> Result<(), Error> {
        let Request {
            device,
            number,
            cursor,
            ref batch,
        } = *request;
        let (mut tree, mut cursors) = match self.current.take() {
            Some(current) => current,
            None => replay(&self.database, |_, _, _| {})?,
        };
        let known = usize::try_from(cursor.seen);
        if known.ok().and_then(|seen| cursors.get(seen)) != Some(&cursor) {
            self.current = Some((tree, cursors));
            return Err(Refusal::Ahead.into());
        }

        let transaction = self.database.transaction()?;
        // Nobody sends a restoration again without a new look at the journal, so it has no number.
        let is_latest = device == RESTORED || is_latest(&transaction, device, number)?;
        if is_latest && cursors.last() == Some(&cursor) {
            let mut end = cursor;
            let mut sizes = sizes.iter().copied();
            if let Note::Deletion = note {
                transaction
                    .prepare_cached("INSERT OR IGNORE INTO deletions VALUES (?1)")?
                    .execute([cursor.seen + 1])?;
            }
            for (index, (op, chunks)) in batch.iter().enumerate() {
                tree.apply(op).map_err(Refusal::Op)?;
                refuse_foreign(op)?;
                if let Some(Content(content)) = op.content() {
                    // If they are garbage again before the next collection, their time begins anew.
                    let mut note =
                        transaction.prepare_cached("DELETE FROM garbage WHERE chunk = ?1")?;
                    for chunk in chunks {
                        note.execute([chunk.as_bytes()])?;
                    }
                    let chunks: Vec<u8> = chunks.iter().flat_map(Hash::as_bytes).copied().collect();
                    let size = sizes.next().flatten().map(u64::cast_signed);
                    transaction
                        .prepare_cached("INSERT OR REPLACE INTO contents VALUES (?1, ?2, ?3)")?
                        .execute((content, chunks, size))?;
                    transaction
                        .prepare_cached("DELETE FROM gone WHERE content = ?1")?
                        .execute([content])?;
                }
                end = end.after(&(device, op.clone()));
                cursors.push(end);
                append(&transaction, end.seen, device, op)?;
                if let Note::Undo(origins) = note
                    && let Some(Some(origin)) = origins.get(index)
                {
                    // It can be from an undo itself.
                    let mut note = transaction.prepare_cached(
                        "INSERT INTO undone VALUES
                         (?1, coalesce((SELECT origin FROM undone WHERE entry = ?2), ?2))",
                    )?;
                    note.execute((end.seen, origin))?;
                }
            }
        }
        transaction.commit()?;
        self.current = Some((tree, cursors));
        Ok(())
    }
}

/// For [`read`].
const AFTER: &str = "SELECT device, op, id, parent, name, content FROM journal
    WHERE entry > ?1 ORDER BY entry";

/// What the journal needs to know beside its entries.
#[derive(Clone, Copy)]
enum Note<'a> {
    Nothing,
    /// A browser deletes something with all that is in it.
    Deletion,
    /// The entry that each of them brings back, see the table `undone`.
    Undo(&'a [Option<i64>]),
}

/// What is in the column `chunks` of a content.
fn hashes(chunks: &[u8]) -> impl Iterator<Item = Hash> {
    let (hashes, _) = chunks.as_chunks();
    hashes.iter().copied().map(Hash::from_bytes)
}

/// Whatever is called like this is not from our program, or its user would never get it.
fn refuse_foreign(op: &Op) -> Result<(), Refusal> {
    match op {
        Op::Create { parent, name, .. } | Op::Move { parent, name, .. }
            if is_never_synced(*parent, name) =>
        {
            Err(Refusal::Op(engine::Error::InvalidName))
        }
        _ => Ok(()),
    }
}

/// Whether the device has to send the chunk again.
fn is_missing(error: &io::Error) -> bool {
    matches!(error.kind(), ErrorKind::NotFound | ErrorKind::InvalidData)
}

/// Whoever panicked with the lock left nothing half done: SQLite takes back what was not committed,
/// and [`Journal::current`] is `None` then.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn open_database(folder: &Path, name: &str, tables: &str) -> Result<Connection, Error> {
    let database = Connection::open(folder.join(name))?;
    database.pragma_update(None, "journal_mode", "WAL")?;
    // What a device was told must survive a power failure.
    database.pragma_update(None, "synchronous", "FULL")?;
    database.execute_batch(tables)?;
    // The last commit may be from a process that was killed before it was safe.
    let checkpoint = "PRAGMA wal_checkpoint";
    let (is_busy, frames): (bool, i64) =
        database.query_row(checkpoint, (), |row| Ok((row.get(0)?, row.get(1)?)))?;
    // If another process does the same right now, it syncs the WAL, and this one learns nothing else.
    if frames < 0 && !is_busy {
        // The switch to the WAL failed. SQLite does not say so and goes on without one, and then a
        // power failure can undo the last commit.
        return Err(io::Error::other("the database has no WAL").into());
    }
    // Otherwise nobody notices if the last entries are missing, or something in another table.
    let answer: String = database.query_row("PRAGMA quick_check(1)", (), |row| row.get(0))?;
    if answer != "ok" {
        return Err(io::Error::other(format!("{name} is damaged: {answer}")).into());
    }
    // SQLite does this too, but goes on if it fails. Then a power failure could take the whole WAL.
    storage::sync_folder(folder)?;
    Ok(database)
}

/// The journal once more, after [`open_database`]. SQLite lets it be read while another connection writes.
fn open_to_read(folder: &Path) -> rusqlite::Result<Connection> {
    let database = Connection::open(folder.join("journal.sqlite"))?;
    database.pragma_update(None, "query_only", true)?;
    Ok(database)
}

/// What the whole journal leads to, and the cursor before the first entry and after every one. Calls
/// `each` before every entry, with the tree and the number of entries until then.
fn replay(
    database: &Connection,
    mut each: impl FnMut(&Tree, i64, &(i64, Op)),
) -> Result<(Tree, Vec<Cursor>), Error> {
    let mut entries = database.prepare(
        "SELECT device, op, id, parent, name, content, entry FROM journal ORDER BY entry",
    )?;
    let (mut tree, mut cursor) = (Tree::default(), Cursor::START);
    let mut cursors = vec![cursor];
    for entry in entries.query_map((), |row| Ok((row.get(6)?, read(row)?)))? {
        let (number, entry): (i64, _) = entry?;
        each(&tree, cursor.seen, &entry);
        cursor = cursor.after(&entry);
        check_number(number, cursor.seen)?;
        let applied = tree.apply(&entry.1);
        applied.map_err(|error| io::Error::other(format!("the journal is damaged: {error:?}")))?;
        cursors.push(cursor);
    }
    Ok((tree, cursors))
}

/// SQLite does not notice every damaged page, and cursors count the entries.
fn check_number(number: i64, expected: i64) -> io::Result<()> {
    if number == expected {
        Ok(())
    } else {
        let message = format!("the journal has no entry {expected}");
        Err(io::Error::other(message))
    }
}

/// Whether [`is_latest`] would say no.
fn is_overtaken(database: &Connection, device: i64, number: i64) -> rusqlite::Result<bool> {
    database
        .prepare_cached("SELECT 1 FROM devices WHERE device = ?1 AND latest >= ?2")?
        .exists((device, number))
}

/// Whether the device sent no later request before. Notes the number of this one.
fn is_latest(database: &Connection, device: i64, number: i64) -> rusqlite::Result<bool> {
    let changed = database
        .prepare_cached(
            "INSERT INTO devices VALUES (?1, ?2) ON CONFLICT DO UPDATE
             SET latest = excluded.latest WHERE excluded.latest > latest",
        )?
        .execute((device, number))?;
    Ok(changed == 1)
}

/// For a device that does not count its requests itself. There is none if it was revoked.
fn next_number(database: &Connection, device: i64) -> Result<i64, Error> {
    let latest: Option<i64> = database
        .prepare_cached("SELECT latest FROM devices WHERE device = ?1")?
        .query_row([device], |row| row.get(0))
        .optional()?;
    let next = latest.unwrap_or(0).checked_add(1);
    Ok(next.ok_or(Refusal::Denied)?)
}

fn is_retired(database: &Connection, device: i64) -> rusqlite::Result<bool> {
    database
        .prepare_cached("SELECT 1 FROM devices WHERE device = ?1 AND latest = ?2")?
        .exists((device, i64::MAX))
}

fn append(database: &Connection, entry: i64, device: i64, op: &Op) -> rusqlite::Result<usize> {
    let (name_of_op, id, place) = match op {
        Op::Create {
            id, parent, name, ..
        } => ("create", id, Some((parent, name))),
        Op::Edit { id, .. } => ("edit", id, None),
        Op::Move { id, parent, name } => ("move", id, Some((parent, name))),
        Op::Delete { id } => ("delete", id, None),
    };
    database
        .prepare_cached("INSERT INTO journal VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)")?
        .execute((
            entry,
            device,
            name_of_op,
            id.0.to_be_bytes(),
            place.map(|(parent, _)| parent.0.to_be_bytes()),
            place.map(|(_, name)| name),
            op.content().map(|content| content.0),
            seconds(),
        ))
}

fn read(row: &Row) -> rusqlite::Result<(i64, Op)> {
    let op: String = row.get(1)?;
    let id = FileId(u128::from_be_bytes(row.get(2)?));
    let parent = || Ok::<_, rusqlite::Error>(FileId(u128::from_be_bytes(row.get(3)?)));
    let op = match &*op {
        "create" => Op::Create {
            id,
            parent: parent()?,
            name: row.get(4)?,
            kind: row
                .get::<_, Option<_>>(5)?
                .map_or(Kind::Folder, |content| Kind::File(Content(content))),
        },
        "edit" => Op::Edit {
            id,
            content: Content(row.get(5)?),
        },
        "move" => Op::Move {
            id,
            parent: parent()?,
            name: row.get(4)?,
        },
        "delete" => Op::Delete { id },
        _ => {
            let error = format!("unknown operation {op:?}").into();
            return Err(rusqlite::Error::FromSqlConversionFailure(
                1,
                Type::Text,
                error,
            ));
        }
    };
    Ok((row.get(0)?, op))
}

fn random<const N: usize>() -> io::Result<[u8; N]> {
    let mut bytes = [0; N];
    getrandom::fill(&mut bytes)?;
    Ok(bytes)
}
