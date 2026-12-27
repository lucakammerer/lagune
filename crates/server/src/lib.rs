//! The server: what every device has to know, in the order in which it happened.

mod accounts;
mod network;

use std::{
    io::{self, ErrorKind},
    path::Path,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};

use blake3::{Hash, Hasher};
use engine::{Content, FileId, Kind, Op, Tree, is_never_synced};
use protocol::{Batch, Refusal};
use rusqlite::{Connection, OptionalExtension, Row, types::Type};
use storage::Store;
use tokio::sync::Semaphore;

pub use accounts::Accounts;
pub use network::serve;

/// Asks what happened since the device knew `seen` entries of the journal.
pub struct Request {
    /// From [`Accounts::enter`], never from the device itself.
    pub device: i64,
    /// Higher than that of every earlier request of this device.
    pub number: i64,
    pub seen: i64,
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
    // Closed before the store, whose lock is also that of the journal.
    journal: Mutex<Journal>,
    pub store: Store,
    /// See [`network::wait_for_place`].
    places: Arc<Semaphore>,
}

struct Journal {
    database: Connection,
    /// What the whole journal leads to, and its length. `None` if a request failed halfway, because
    /// then only the database knows what is true.
    current: Option<(Tree, i64)>,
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
        content BLOB
    ) STRICT;
    -- The hashes of the chunks of every content, one after the other.
    CREATE TABLE IF NOT EXISTS contents (
        content BLOB PRIMARY KEY,
        chunks BLOB NOT NULL
    ) STRICT, WITHOUT ROWID;
    -- The highest number of a request from each device.
    CREATE TABLE IF NOT EXISTS devices (
        device INTEGER PRIMARY KEY,
        latest INTEGER NOT NULL
    ) STRICT;
    COMMIT;
";

impl Server {
    /// The folder has to exist. The chunks are in it too, and their lock is also that of the journal.
    pub fn open(folder: &Path) -> Result<Self, Error> {
        let store = Store::open(folder)?;
        let database = open_database(folder, "journal.sqlite", TABLES)?;
        let current = Some(replay(&database)?);
        let journal = Mutex::new(Journal { database, current });
        Ok(Self {
            journal,
            store,
            places: Arc::new(Semaphore::new(network::PLACES)),
        })
    }

    /// Everything that happened after entry `seen` of the journal, and which device did it.
    ///
    /// Applies the batch first, unless the device has not seen the whole journal: it may be about to
    /// undo what it does not know. Nor if a later request was faster, even one that was refused: the
    /// device gave up on this one, and its user may have taken the change back.
    pub fn handle(&self, request: &Request) -> Result<Vec<(i64, Op)>, Error> {
        // This can take minutes, so others must not wait for it.
        let verified = self.verify(&request.batch, request.device, request.number);
        let mut journal = lock(&self.journal);
        let result = verified.and_then(|()| journal.answer(request));
        if result.is_err() {
            // What failed took the number back with it.
            is_latest(&journal.database, request.device, request.number)?;
        }
        result
    }

    /// From now on this device changes nothing, not even with a request that is under way.
    fn retire(&self, device: i64) -> rusqlite::Result<bool> {
        is_latest(&lock(&self.journal).database, device, i64::MAX)
    }

    /// The chunks of a content, in order. `None` if no file ever had it.
    pub fn chunks(&self, content: Content) -> Result<Option<Vec<Hash>>, Error> {
        let chunks: Option<Vec<u8>> = lock(&self.journal)
            .database
            .prepare_cached("SELECT chunks FROM contents WHERE content = ?1")?
            .query_row([content.0], |row| row.get(0))
            .optional()?;
        let hashes = |chunks: Vec<u8>| {
            let (hashes, _) = chunks.as_chunks();
            hashes.iter().copied().map(Hash::from_bytes).collect()
        };
        Ok(chunks.map(hashes))
    }

    /// Reads all chunks of the batch, because what the journal names must be there.
    ///
    /// Stops if a later request was faster or the device was revoked, because then the journal does not
    /// take the batch. This could go on for hours otherwise: a file can name the same chunk any number
    /// of times.
    fn verify(&self, batch: &Batch, device: i64, number: i64) -> Result<(), Error> {
        let mut missing = Vec::new();
        for (op, chunks) in batch {
            let Some(Content(content)) = op.content() else {
                continue;
            };
            let mut hasher = Hasher::new();
            for hash in chunks {
                if is_overtaken(&lock(&self.journal).database, device, number)? {
                    return Ok(());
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
        }
        if missing.is_empty() {
            Ok(())
        } else {
            Err(Refusal::Missing(missing).into())
        }
    }
}

impl Journal {
    fn answer(&mut self, request: &Request) -> Result<Vec<(i64, Op)>, Error> {
        let Request {
            device,
            number,
            seen,
            ref batch,
        } = *request;
        let (mut tree, mut len) = match self.current.take() {
            Some(current) => current,
            None => replay(&self.database)?,
        };
        if seen > len {
            self.current = Some((tree, len));
            return Err(Refusal::Ahead.into());
        }

        let transaction = self.database.transaction()?;
        if is_latest(&transaction, device, number)? && seen == len {
            for (op, chunks) in batch {
                tree.apply(op).map_err(Refusal::Op)?;
                if let Op::Create { parent, name, .. } | Op::Move { parent, name, .. } = op
                    && is_never_synced(*parent, name)
                {
                    return Err(Refusal::Op(engine::Error::InvalidName).into());
                }
                if let Some(Content(content)) = op.content() {
                    let chunks: Vec<u8> = chunks.iter().flat_map(Hash::as_bytes).copied().collect();
                    transaction
                        .prepare_cached("INSERT OR REPLACE INTO contents VALUES (?1, ?2)")?
                        .execute((content, chunks))?;
                }
                len += 1;
                append(&transaction, len, device, op)?;
            }
        }
        transaction.commit()?;
        self.current = Some((tree, len));

        let mut entries = self.database.prepare_cached(
            "SELECT device, op, id, parent, name, content FROM journal
             WHERE entry > ?1 ORDER BY entry",
        )?;
        let entries = entries.query_map([seen], read)?;
        Ok(entries.collect::<Result<_, _>>()?)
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

/// What the whole journal leads to, and its length.
fn replay(database: &Connection) -> Result<(Tree, i64), Error> {
    let mut entries = database.prepare(
        "SELECT device, op, id, parent, name, content, entry FROM journal ORDER BY entry",
    )?;
    let (mut tree, mut len) = (Tree::default(), 0);
    for entry in entries.query_map((), |row| Ok((row.get(6)?, read(row)?.1)))? {
        let (entry, op): (i64, _) = entry?;
        len += 1;
        // SQLite does not notice every damaged page, and cursors count the entries.
        if entry != len {
            return Err(io::Error::other(format!("the journal has no entry {len}")).into());
        }
        let applied = tree.apply(&op);
        applied.map_err(|error| io::Error::other(format!("the journal is damaged: {error:?}")))?;
    }
    Ok((tree, len))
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
        .prepare_cached("INSERT INTO journal VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)")?
        .execute((
            entry,
            device,
            name_of_op,
            id.0.to_be_bytes(),
            place.map(|(parent, _)| parent.0.to_be_bytes()),
            place.map(|(_, name)| name),
            op.content().map(|content| content.0),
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
