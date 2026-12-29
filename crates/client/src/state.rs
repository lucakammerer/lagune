//! What a device has to know after a restart, in SQLite.

use std::{
    collections::BTreeMap,
    fs::File,
    io::{self, ErrorKind},
    os::unix::fs::OpenOptionsExt,
    path::Path,
    thread,
    time::Duration,
};

use blake3::Hash;
use engine::{FileId, Kind, Node, Op, Synced, Tree};
use protocol::{Cursor, decode, encode};
use rusqlite::{Connection, ErrorCode, OptionalExtension, types::Value};
use rustix::{
    fs::{FlockOperation, fcntl_lock},
    io::Errno,
    process::{Flock, FlockType, fcntl_getlk},
};
use serde::{Serialize, de::DeserializeOwned};

use crate::keys::{Changes, Key, Keys};

/// What an entry is about. The numbers are stored.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Part {
    /// One of the names below.
    Single = 0,
    Synced = 1,
    Remote = 2,
    /// Which file has which id, and whether it is only prepared.
    Key = 3,
    /// [`Cursor::check`] after each entry of the journal, by its number.
    Check = 4,
}

/// How many entries of the journal are in the remote tree.
const SEEN: &[u8] = b"seen";
/// The number of the last request.
const SENT: &[u8] = b"sent";
/// The operations of the last request that had any, unless it was answered.
const PENDING: &[u8] = b"pending";
/// How to recognise the synced folder.
const MARK: &[u8] = b"mark";

/// The file beside the state that the process that syncs has locked.
const LOCK: &str = "running";

/// Collects changes until [`State::commit`] stores them all at once. If that fails, they are part of
/// the next one.
pub(crate) struct State {
    database: Connection,
    changes: BTreeMap<(Part, Vec<u8>), Option<Vec<u8>>>,
    /// It ends with the process.
    _lock: Option<File>,
}

/// What the last process knew.
pub(crate) struct Loaded {
    pub synced: Synced,
    pub remote: Tree,
    pub cursor: Cursor,
    pub sent: i64,
    pub pending: Vec<Op>,
    /// `None` if there was no process before this one.
    pub mark: Option<Key>,
    pub keys: Keys,
}

impl State {
    /// Opens the file `path`, or creates it. Its folder has to exist. Fails if another process has
    /// opened a state in that folder like this.
    pub fn open(path: &Path) -> io::Result<(Self, Loaded)> {
        let lock = lock(path.parent().unwrap_or(path))?;
        Self::load(path, Some(lock))
    }

    /// The same, but only to look at it, also while another process has it. That one cannot commit
    /// anything before this is dropped, so it does nothing meanwhile, except for what it has begun.
    /// This one never can.
    pub fn look(path: &Path) -> io::Result<(Self, Loaded)> {
        Self::load(path, None)
    }

    fn load(path: &Path, lock: Option<File>) -> io::Result<(Self, Loaded)> {
        // It has the names of all files, so it is only for this user. SQLite does the same with the
        // files beside it.
        let mut only_ours = File::options();
        only_ours.write(true).create_new(true).mode(0o600);
        match only_ours.open(path) {
            Err(error) if error.kind() != ErrorKind::AlreadyExists => return Err(error),
            _ => {}
        }
        let open = || {
            let database = Connection::open(path)?;
            // Whoever looks at a large folder needs a while.
            database.busy_timeout(Duration::from_secs(24 * 60 * 60))?;
            use_wal(&database)?;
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
            if lock.is_none() {
                database.execute_batch("BEGIN IMMEDIATE")?;
            }
            Ok(database)
        };
        let only_looks = lock.is_none();
        let state = Self {
            database: open().map_err(failed)?,
            changes: BTreeMap::new(),
            _lock: lock,
        };
        if !only_looks {
            state.check_wal()?;
            // SQLite does this too, but goes on if it fails. Then a power failure could take the
            // whole WAL.
            let folder = path.canonicalize()?;
            storage::sync_folder(folder.parent().expect("it is a file"))?;
        }
        state.check()?;
        let loaded = state.loaded()?;
        Ok((state, loaded))
    }

    /// What is stored now, without the changes that were not committed.
    pub fn loaded(&self) -> io::Result<Loaded> {
        // Of each part, only one entry at a time is in memory as it is stored.
        let mut nodes = BTreeMap::<_, Vec<_>>::new();
        self.read(Part::Remote, |key, value| {
            let node: Node = decode(value)?;
            let siblings = nodes.entry(node.parent).or_default();
            siblings.push((id(key)?, node));
            Ok(())
        })?;
        let remote = tree(nodes)?;
        let mut synced = Synced::default();
        self.read(Part::Synced, |key, value| {
            synced.load(id(key)?, decode(value)?);
            Ok(())
        })?;
        synced.share(&remote);
        let mut keys = Keys::default();
        self.read(Part::Key, |key, value| {
            let (id_part, key) = key.split_at_checked(16).ok_or_else(damaged)?;
            keys.load(id(id_part)?, key.into(), decode(value)?);
            Ok(())
        })?;
        let seen: i64 = self.single(SEEN)?.unwrap_or_default();
        let check = self.value(Part::Check, &seen.to_be_bytes())?;
        Ok(Loaded {
            synced,
            remote,
            cursor: Cursor {
                seen,
                check: check.unwrap_or(Cursor::START.check),
            },
            sent: self.single(SENT)?.unwrap_or_default(),
            pending: self.single(PENDING)?.unwrap_or_default(),
            mark: self.single(MARK)?,
            keys,
        })
    }

    /// Fails if SQLite did not switch to the WAL, which it does not say.
    fn check_wal(&self) -> io::Result<()> {
        let frames: Value = self.ask("PRAGMA wal_checkpoint", 1)?;
        if frames == Value::Integer(-1) {
            return Err(io::Error::other("the state of the device has no WAL"));
        }
        Ok(())
    }

    /// Fails if entries are missing. One without which a file is not on the server would delete that file
    /// here.
    fn check(&self) -> io::Result<()> {
        match self.ask("PRAGMA quick_check(1)", 0)? {
            Value::Text(answer) if answer == "ok" => Ok(()),
            _ => Err(damaged()),
        }
    }

    fn ask(&self, pragma: &str, column: usize) -> io::Result<Value> {
        let answer = self.database.query_row(pragma, (), |row| row.get(column));
        answer.map_err(failed)
    }

    /// Calls `each` with every key and value of `part`, sorted by the key.
    fn read(
        &self,
        part: Part,
        mut each: impl FnMut(&[u8], &[u8]) -> io::Result<()>,
    ) -> io::Result<()> {
        let query = "SELECT key, value FROM state WHERE part = ?1 ORDER BY key";
        let mut entries = self.database.prepare(query).map_err(failed)?;
        let mut entries = entries.query([part as i64]).map_err(failed)?;
        while let Some(entry) = entries.next().map_err(failed)? {
            let bytes = |index| {
                entry
                    .get_ref(index)?
                    .as_blob()
                    .map_err(rusqlite::Error::from)
            };
            each(bytes(0).map_err(failed)?, bytes(1).map_err(failed)?)?;
        }
        Ok(())
    }

    fn single<T: DeserializeOwned>(&self, name: &[u8]) -> io::Result<Option<T>> {
        self.value(Part::Single, name)
    }

    fn value<T: DeserializeOwned>(&self, part: Part, key: &[u8]) -> io::Result<Option<T>> {
        let query = "SELECT value FROM state WHERE part = ?1 AND key = ?2";
        let value: Option<Vec<u8>> = self
            .database
            .query_row(query, (part as i64, key), |row| row.get(0))
            .optional()
            .map_err(failed)?;
        value.map(|value| decode(&value)).transpose()
    }

    /// The check after each entry of the journal that this device has seen.
    pub fn checks(&self) -> io::Result<Vec<Hash>> {
        let mut checks = Vec::new();
        self.read(Part::Check, |_, check| {
            checks.push(decode(check)?);
            Ok(())
        })?;
        Ok(checks)
    }

    fn set(&mut self, part: Part, key: Vec<u8>, value: Option<&impl Serialize>) {
        self.changes.insert((part, key), value.map(encode));
    }

    pub fn set_synced(&mut self, id: FileId, synced: &Synced) {
        let key = id.0.to_be_bytes().to_vec();
        self.set(Part::Synced, key, synced.record(id).as_ref());
    }

    pub fn set_remote(&mut self, id: FileId, remote: &Tree) {
        self.set(Part::Remote, id.0.to_be_bytes().to_vec(), remote.get(id));
    }

    /// The entry before it was the last one until now.
    pub fn set_cursor(&mut self, Cursor { seen, check }: Cursor) {
        self.set(Part::Single, SEEN.into(), Some(&seen));
        self.set(Part::Check, seen.to_be_bytes().into(), Some(&check));
    }

    /// Goes back to `new`, which is an earlier one.
    pub fn rewind(&mut self, old: Cursor, new: Cursor) {
        for seen in new.seen + 1..=old.seen {
            self.set(Part::Check, seen.to_be_bytes().into(), None::<&Hash>);
        }
        self.set(Part::Single, SEEN.into(), Some(&new.seen));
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

fn lock(folder: &Path) -> io::Result<File> {
    let mut options = File::options();
    let file = options.create(true).truncate(false).write(true);
    let file = file.open(folder.join(LOCK))?;
    match fcntl_lock(&file, FlockOperation::NonBlockingLockExclusive) {
        Ok(()) => Ok(file),
        Err(Errno::ACCESS | Errno::AGAIN) => {
            let message = "`lagune sync` is running already";
            Err(io::Error::new(ErrorKind::WouldBlock, message))
        }
        Err(error) => Err(error.into()),
    }
}

/// Whether a process syncs with a state in `folder`. Only looks, so it is never in the way of one that
/// wants the lock.
pub fn is_running(folder: &Path) -> io::Result<bool> {
    match File::open(folder.join(LOCK)) {
        Ok(file) => Ok(fcntl_getlk(&file, &Flock::from(FlockType::WriteLock))?.is_some()),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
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

/// If two processes do this with a new file at once, SQLite refuses one of them without waiting.
fn use_wal(database: &Connection) -> rusqlite::Result<()> {
    loop {
        match database.pragma_update(None, "journal_mode", "WAL") {
            Err(error) if error.sqlite_error_code() == Some(ErrorCode::DatabaseBusy) => {
                thread::sleep(Duration::from_millis(10));
            }
            result => return result,
        }
    }
}

fn failed(error: rusqlite::Error) -> io::Error {
    io::Error::other(format!("cannot store what the device knows: {error}"))
}

#[cfg(test)]
mod tests {
    use std::{env, fs, process, sync::Barrier};

    use engine::{Content, Held, IgnoreFiles, Rules, Scan};

    use super::*;

    /// As if the user asked for a plan just when the first sync begins.
    #[test]
    fn two_programs_can_begin_with_a_new_state_at_once() {
        let folder = env::temp_dir().join(format!("lagune-new-state-{}", process::id()));
        let _ = fs::remove_dir_all(&folder);
        fs::create_dir(&folder).unwrap();
        for round in 0..50 {
            let path = folder.join(round.to_string());
            let start = Barrier::new(2);
            let look = || {
                start.wait();
                State::look(&path).map(drop)
            };
            let results = thread::scope(|scope| {
                [scope.spawn(look), scope.spawn(look)].map(|thread| thread.join().unwrap())
            });
            assert!(results.iter().all(Result::is_ok), "{round}: {results:?}");
        }
        fs::remove_dir_all(folder).unwrap();
    }

    /// The exceptions of versions 0.1.0 and 0.1.1 have the files with rules that went away, and those that
    /// came instead. Their ids are no counts, so what this is about stays ignored until its user changes the
    /// rules here.
    #[test]
    fn what_was_ignored_in_versions_0_1_0_and_0_1_1_stays_so() {
        type RuleFile = (FileId, FileId, &'static str);
        type Exception = (FileId, &'static str, bool, Vec<RuleFile>, Vec<RuleFile>);
        const NONE: Option<()> = None;
        let rules = |id| vec![(FileId(id), FileId::ROOT, ".gitignore")];
        let exception: Exception = (FileId::ROOT, ".env", true, rules(1), rules(u128::MAX));
        let record = (NONE, NONE, NONE, false, NONE, Some(exception), NONE, false);
        let (id, remote) = (FileId(3), Tree::default());
        let mut synced = Synced::default();
        synced.load(id, decode(&encode(&record)).unwrap());
        let rules = Rules::new(IgnoreFiles::default());
        let is_ignored = |synced: &Synced| {
            Scan::new(synced, &remote).is_ignored(&rules, id, FileId::ROOT, ".env", false)
        };
        assert!(is_ignored(&synced));
        let mut local = Tree::default();
        let create = Op::Create {
            id,
            parent: FileId::ROOT,
            name: ".env".into(),
            kind: Kind::File(Content([0; 32])),
        };
        local.apply(&create).unwrap();
        let by_rules = BTreeMap::from([(id, rules.said(".env", false))]);
        synced.keep_ignored(&remote, &local, &by_rules, &Held::default());
        let mut stored = Synced::default();
        let record = synced.record(id).unwrap();
        stored.load(id, decode(&encode(&record)).unwrap());
        assert_eq!(stored, synced);
        assert!(is_ignored(&stored));
    }
}
