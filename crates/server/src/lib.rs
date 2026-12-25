//! The server: what every device has to know, in the order in which it happened.

mod accounts;

use std::{
    io::{self, ErrorKind},
    path::Path,
};

use blake3::{Hash, Hasher};
use engine::{Content, FileId, Kind, Op, Tree};
use rusqlite::{Connection, OptionalExtension, Row, types::Type};
use storage::Store;

pub use accounts::{Accounts, Token};

/// Asks what happened since the device knew `seen` entries of the journal.
pub struct Request {
    /// From [`Accounts::enter`], never from the device itself.
    pub device: i64,
    /// Higher than that of every earlier request of this device.
    pub number: i64,
    pub seen: i64,
    /// What the server should do before, all at once, each with the chunks of its content in order.
    pub batch: Vec<(Op, Vec<Hash>)>,
}

/// Why a request was refused. Unless it is [`Error::Database`], nothing of it was done, but its
/// number counts. After that one, the next answer shows whether it was.
#[derive(Debug)]
pub enum Error {
    /// The device has to send these chunks first. They are not there, or damaged.
    Missing(Vec<Hash>),
    /// The chunks are not what the operation says.
    WrongContent,
    Refused(engine::Error),
    /// The device has seen more than the journal has.
    Ahead,
    /// The name, the password or the token is wrong, or the token was revoked.
    Denied,
    Storage(io::Error),
    Database(rusqlite::Error),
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

/// The files of one account.
pub struct Server {
    // Closed before the store, whose lock is also that of the journal.
    database: Connection,
    pub store: Store,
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
        let database = open_database(&folder.join("journal.sqlite"), TABLES)?;
        let current = Some(replay(&database)?);
        Ok(Self {
            database,
            store,
            current,
        })
    }

    /// Everything that happened after entry `seen` of the journal, and which device did it.
    ///
    /// Applies the batch first, unless the device has not seen the whole journal: it may be about to
    /// undo what it does not know. Nor if a later request was faster, even one that was refused: the
    /// device gave up on this one, and its user may have taken the change back.
    pub fn handle(&mut self, request: &Request) -> Result<Vec<(i64, Op)>, Error> {
        let result = self.answer(request);
        if result.is_err() {
            // What failed took the number back with it.
            is_latest(&self.database, request)?;
        }
        result
    }

    fn answer(&mut self, request: &Request) -> Result<Vec<(i64, Op)>, Error> {
        let Request {
            device,
            seen,
            ref batch,
            ..
        } = *request;
        self.verify(batch)?;
        let (mut tree, mut len) = match self.current.take() {
            Some(current) => current,
            None => replay(&self.database)?,
        };
        if seen > len {
            self.current = Some((tree, len));
            return Err(Error::Ahead);
        }

        let transaction = self.database.transaction()?;
        if is_latest(&transaction, request)? && seen == len {
            for (op, chunks) in batch {
                tree.apply(op).map_err(Error::Refused)?;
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

    /// The chunks of a content, in order. `None` if no file ever had it.
    pub fn chunks(&self, content: Content) -> Result<Option<Vec<Hash>>, Error> {
        let chunks: Option<Vec<u8>> = self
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
    fn verify(&self, batch: &[(Op, Vec<Hash>)]) -> Result<(), Error> {
        let mut missing = Vec::new();
        for (op, chunks) in batch {
            let Some(Content(content)) = op.content() else {
                continue;
            };
            let mut hasher = Hasher::new();
            for hash in chunks {
                match self.store.secure(hash) {
                    Ok(bytes) => {
                        hasher.update(&bytes);
                    }
                    Err(error) => match error.kind() {
                        ErrorKind::NotFound | ErrorKind::InvalidData => missing.push(*hash),
                        _ => return Err(error.into()),
                    },
                }
            }
            if missing.is_empty() && hasher.finalize() != content {
                return Err(Error::WrongContent);
            }
        }
        if missing.is_empty() {
            Ok(())
        } else {
            Err(Error::Missing(missing))
        }
    }
}

fn open_database(path: &Path, tables: &str) -> rusqlite::Result<Connection> {
    let database = Connection::open(path)?;
    database.pragma_update(None, "journal_mode", "WAL")?;
    // What a device was told must survive a power failure.
    database.pragma_update(None, "synchronous", "FULL")?;
    database.execute_batch(tables)?;
    // The last commit may be from a process that was killed before it was safe.
    database.execute_batch("PRAGMA wal_checkpoint")?;
    Ok(database)
}

/// What the whole journal leads to, and its length.
fn replay(database: &Connection) -> Result<(Tree, i64), Error> {
    let mut entries = database
        .prepare("SELECT device, op, id, parent, name, content FROM journal ORDER BY entry")?;
    let (mut tree, mut len) = (Tree::default(), 0);
    for entry in entries.query_map((), read)? {
        tree.apply(&entry?.1).map_err(Error::Refused)?;
        len += 1;
    }
    Ok((tree, len))
}

/// Whether the device sent no later request before. Notes the number of this one.
fn is_latest(database: &Connection, request: &Request) -> rusqlite::Result<bool> {
    let changed = database
        .prepare_cached(
            "INSERT INTO devices VALUES (?1, ?2) ON CONFLICT DO UPDATE
             SET latest = excluded.latest WHERE excluded.latest > latest",
        )?
        .execute((request.device, request.number))?;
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
