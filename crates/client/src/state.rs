//! What a device has to know after a restart, in SQLite.

use std::{
    collections::BTreeMap,
    io::{self, ErrorKind},
    path::Path,
};

use engine::{FileId, Kind, Node, Op, Record, Synced, Tree};
use protocol::{decode, encode};
use rusqlite::{Connection, ErrorCode, types::Value};
use serde::{Serialize, de::DeserializeOwned};

use crate::folder::{Changes, Key};

/// What an entry is about. The numbers are stored.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Part {
    /// One of the names below.
    Single = 0,
    Synced = 1,
    Remote = 2,
    /// Which file has which id, and whether it is only prepared.
    Key = 3,
}

/// How many entries of the journal are in the remote tree.
const SEEN: &[u8] = b"seen";
/// The number of the last request.
const SENT: &[u8] = b"sent";
/// The operations of the last request that had any, unless it was answered.
const PENDING: &[u8] = b"pending";
/// How to recognise the synced folder.
const MARK: &[u8] = b"mark";

/// Collects changes until [`State::commit`] stores them all at once. If that fails, they are part of
/// the next one.
pub(crate) struct State {
    database: Connection,
    changes: BTreeMap<(Part, Vec<u8>), Option<Vec<u8>>>,
}

/// What the last process knew.
pub(crate) struct Loaded {
    pub synced: Synced,
    pub remote: Tree,
    pub seen: i64,
    pub sent: i64,
    pub pending: Vec<Op>,
    /// `None` if there was no process before this one.
    pub mark: Option<Key>,
    pub keys: Vec<((FileId, Key), bool)>,
}

impl State {
    /// Opens the file `path`, or creates it. Its folder has to exist. Fails if another process has it.
    pub fn open(path: &Path) -> io::Result<(Self, Loaded)> {
        let open = || {
            let database = Connection::open(path)?;
            // The lock is from the system, so it ends with the process.
            database.pragma_update(None, "locking_mode", "EXCLUSIVE")?;
            database.pragma_update(None, "journal_mode", "WAL")?;
            // The number of a request must survive a power failure before the request is sent.
            database.pragma_update(None, "synchronous", "FULL")?;
            database.execute_batch(
                "BEGIN IMMEDIATE;
                CREATE TABLE IF NOT EXISTS state (
                    part INTEGER NOT NULL,
                    key BLOB NOT NULL,
                    value BLOB NOT NULL,
                    PRIMARY KEY (part, key)
                ) STRICT, WITHOUT ROWID;
                COMMIT",
            )?;
            Ok(database)
        };
        let state = Self {
            database: open().map_err(|error: rusqlite::Error| match error.sqlite_error_code() {
                Some(ErrorCode::DatabaseBusy) => {
                    let message = "another process syncs with this login already";
                    io::Error::new(ErrorKind::WouldBlock, message)
                }
                _ => failed(error),
            })?,
            changes: BTreeMap::new(),
        };
        state.check()?;
        // SQLite does this too, but goes on if it fails. Then a power failure could take the whole WAL.
        let folder = path.canonicalize()?;
        storage::sync_folder(folder.parent().expect("it is a file"))?;
        let mut nodes = BTreeMap::<_, Vec<_>>::new();
        for (key, value) in state.read(Part::Remote)? {
            let node: Node = decode(&value)?;
            nodes
                .entry(node.parent)
                .or_default()
                .push((id(&key)?, node));
        }
        let synced = state.read(Part::Synced)?.into_iter();
        let synced = synced.map(|(key, record)| Ok((id(&key)?, decode::<Record>(&record)?)));
        let keys = state.read(Part::Key)?.into_iter().map(|(key, value)| {
            let (id_part, key) = key.split_at_checked(16).ok_or_else(damaged)?;
            Ok(((id(id_part)?, key.to_vec()), decode(&value)?))
        });
        let loaded = Loaded {
            synced: synced.collect::<io::Result<_>>()?,
            remote: tree(nodes)?,
            seen: state.single(SEEN)?.unwrap_or_default(),
            sent: state.single(SENT)?.unwrap_or_default(),
            pending: state.single(PENDING)?.unwrap_or_default(),
            mark: state.single(MARK)?,
            keys: keys.collect::<io::Result<_>>()?,
        };
        Ok((state, loaded))
    }

    /// Fails if SQLite did not switch to the WAL, which it does not say, or if entries are missing. One
    /// without which a file is not on the server would delete that file here.
    fn check(&self) -> io::Result<()> {
        let ask = |pragma, column| {
            let answer = self.database.query_row(pragma, (), |row| row.get(column));
            answer.map_err(failed)
        };
        let frames: Value = ask("PRAGMA wal_checkpoint", 1)?;
        if frames == Value::Integer(-1) {
            return Err(io::Error::other("the state of the device has no WAL"));
        }
        match ask("PRAGMA quick_check(1)", 0)? {
            Value::Text(answer) if answer == "ok" => Ok(()),
            _ => Err(damaged()),
        }
    }

    fn read(&self, part: Part) -> io::Result<Vec<(Vec<u8>, Vec<u8>)>> {
        let read = || {
            let query = "SELECT key, value FROM state WHERE part = ?1 ORDER BY key";
            let mut entries = self.database.prepare(query)?;
            let entries = entries.query_map([part as i64], |row| Ok((row.get(0)?, row.get(1)?)))?;
            entries.collect::<Result<_, _>>()
        };
        read().map_err(failed)
    }

    fn single<T: DeserializeOwned>(&self, name: &[u8]) -> io::Result<Option<T>> {
        let singles = self.read(Part::Single)?;
        let value = singles.iter().find(|(key, _)| key == name);
        value.map(|(_, value)| decode(value)).transpose()
    }

    fn set(&mut self, part: Part, key: Vec<u8>, value: Option<&impl Serialize>) {
        self.changes.insert((part, key), value.map(encode));
    }

    pub fn set_synced(&mut self, id: FileId, synced: &Synced) {
        let key = id.0.to_be_bytes().to_vec();
        self.set(Part::Synced, key, synced.record(id).as_ref());
    }

    /// `remote` has `seen` entries of the journal, and the last one was about `id`.
    pub fn set_remote(&mut self, id: FileId, remote: &Tree, seen: i64) {
        self.set(Part::Remote, id.0.to_be_bytes().to_vec(), remote.get(id));
        self.set(Part::Single, SEEN.into(), Some(&seen));
    }

    pub fn set_sent(&mut self, sent: i64) {
        self.set(Part::Single, SENT.into(), Some(&sent));
    }

    pub fn set_pending(&mut self, ops: &Vec<Op>) {
        self.set(Part::Single, PENDING.into(), Some(ops));
    }

    pub fn set_mark(&mut self, mark: &Key) {
        self.set(Part::Single, MARK.into(), Some(mark));
    }

    pub fn set_keys(&mut self, keys: Changes) {
        for ((id, key), is_prepared) in keys {
            let key = [&id.0.to_be_bytes()[..], &key].concat();
            self.set(Part::Key, key, is_prepared.as_ref());
        }
    }

    /// When this returns, everything until now survives a power failure.
    pub fn commit(&mut self) -> io::Result<()> {
        if self.changes.is_empty() {
            return Ok(());
        }
        let mut commit = || {
            let transaction = self.database.transaction()?;
            for ((part, key), value) in &self.changes {
                let part = *part as i64;
                match value {
                    Some(value) => transaction
                        .prepare_cached("INSERT OR REPLACE INTO state VALUES (?1, ?2, ?3)")?
                        .execute((part, key, value))?,
                    None => transaction
                        .prepare_cached("DELETE FROM state WHERE part = ?1 AND key = ?2")?
                        .execute((part, key))?,
                };
            }
            transaction.commit()
        };
        commit().map_err(failed)?;
        self.changes.clear();
        Ok(())
    }
}

/// The tree of these nodes by parent.
fn tree(mut nodes: BTreeMap<FileId, Vec<(FileId, Node)>>) -> io::Result<Tree> {
    let mut tree = Tree::default();
    let mut folders = vec![FileId::ROOT];
    while let Some(folder) = folders.pop() {
        for (id, node) in nodes.remove(&folder).unwrap_or_default() {
            if node.kind == Kind::Folder {
                folders.push(id);
            }
            let Node { parent, name, kind } = node;
            let op = Op::Create {
                id,
                parent,
                name,
                kind,
            };
            tree.apply(&op).map_err(|_| damaged())?;
        }
    }
    match nodes.is_empty() {
        true => Ok(tree),
        false => Err(damaged()),
    }
}

fn id(key: &[u8]) -> io::Result<FileId> {
    let bytes = key.try_into().map_err(|_| damaged())?;
    Ok(FileId(u128::from_be_bytes(bytes)))
}

fn damaged() -> io::Error {
    io::Error::new(ErrorKind::InvalidData, "what the device knows is damaged")
}

fn failed(error: rusqlite::Error) -> io::Error {
    io::Error::other(format!("cannot store what the device knows: {error}"))
}
