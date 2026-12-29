//! Copies everything while the server goes on. The copy is a folder like that of a server, so putting it
//! back is all that a restoration needs.

use std::{
    collections::{BTreeSet, HashSet},
    fs::{self, DirBuilder, File, OpenOptions},
    io::{self, ErrorKind},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::Path,
};

use blake3::{Hash, Hasher};
use rusqlite::{Connection, OpenFlags, types::ValueRef};
use storage::Store;

use crate::{Error, garbage::has_lost_chunks, hashes, is_missing};

/// What [`back_up`] did.
#[derive(Default)]
pub struct BackedUp {
    pub accounts: usize,
    /// How much was not in the copy before.
    pub bytes: u64,
    /// How many contents are not whole in the folder itself, nor in the copy.
    pub lost: usize,
}

/// Finds something if the copy has an account that the server does not know.
const OTHER_ACCOUNTS: &str = "SELECT 1 FROM earlier.accounts AS old
    WHERE NOT EXISTS (SELECT 1 FROM main.accounts AS new WHERE new.id = old.id)";

/// Finds something if the journal is not the one in the copy with more entries at its end.
const OTHER_ENTRIES: &str = "SELECT 1 FROM earlier.journal AS old
    LEFT JOIN main.journal AS new ON new.entry = old.entry WHERE new.entry IS NULL
    OR (new.device, new.op, new.id, new.parent, new.name, new.content)
    IS NOT (old.device, old.op, old.id, old.parent, old.name, old.content)";

/// Brings the copy in `copy` up to date with the accounts in `folder`. Chunks never change, so it only
/// takes those that are new, and it never removes one. A journal gets its place in one step, when all chunks
/// that it names are there. So the copy is whole at any time, also if this is killed.
///
/// Fails if the copy knows something that the server does not: it is from another one, or the server has
/// lost something, and then the copy is what its owner needs.
pub fn back_up(folder: &Path, copy: &Path) -> Result<BackedUp, Error> {
    make_private(copy)?;
    let lock = File::create(copy.join("lock"))?;
    lock.try_lock().map_err(|error| {
        let copy = copy.display();
        io::Error::other(format!("does another backup write to {copy}? {error}"))
    })?;

    let mut result = BackedUp::default();
    let unfinished = copy.join("accounts.unfinished");
    let mut done = BTreeSet::new();
    // The accounts come last. Whoever is signed out in between then stays so after a restoration.
    loop {
        let accounts = snapshot(&folder.join("accounts.sqlite"), &unfinished)?;
        check_follows(&accounts, &copy.join("accounts.sqlite"), OTHER_ACCOUNTS)?;
        let ids = accounts
            .prepare("SELECT id FROM accounts")?
            .query_map((), |row| row.get(0))?
            .collect::<Result<BTreeSet<String>, _>>()?;
        // Somebody can have made one meanwhile.
        let new: Vec<_> = ids.difference(&done).cloned().collect();
        if new.is_empty() {
            break;
        }
        for id in new {
            copy_account(&folder.join(&id), &copy.join(&id), &mut result)?;
            done.insert(id);
        }
    }
    replace(&unfinished, copy, "accounts.sqlite")?;
    result.accounts = done.len();
    Ok(result)
}

fn copy_account(folder: &Path, copy: &Path, result: &mut BackedUp) -> Result<(), Error> {
    make_private(copy)?;
    let journal = folder.join("journal.sqlite");
    if !has_journal(folder)? {
        // Nobody has used the account yet, or it is lost.
        return match copy.join("journal.sqlite").try_exists()? || has_chunks(folder)? {
            true => Err(io::Error::other(format!("{} is missing", journal.display())).into()),
            false => Ok(()),
        };
    }
    // It also removes what a killed one has left.
    let store = Store::open(copy)?;
    let unfinished = copy.join("unfinished").join("journal.sqlite");
    let mut lost = HashSet::new();
    loop {
        let snapshot = snapshot(&journal, &unfinished)?;
        check_follows(&snapshot, &copy.join("journal.sqlite"), OTHER_ENTRIES)?;
        if has_lost_chunks(&snapshot)? {
            let message = format!("{} has a version without chunks", journal.display());
            return Err(io::Error::other(message).into());
        }
        let missing = copy_chunks(&snapshot, folder, &store, result)?;
        // The server may have let an old version go since the snapshot. The next one does not name it any
        // more. What is missing then too is lost.
        if missing.is_subset(&lost) {
            result.lost += missing.len();
            break;
        }
        lost = missing;
    }
    replace(&unfinished, copy, "journal.sqlite")
}

/// Whether somebody has used the account in `folder`. The server makes all tables in one step.
pub fn has_journal(folder: &Path) -> Result<bool, Error> {
    let place = folder.join("journal.sqlite");
    if !place.try_exists()? {
        return Ok(false);
    }
    let journal = Connection::open_with_flags(place, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let mut table = journal.prepare("SELECT 1 FROM sqlite_schema WHERE name = 'journal'")?;
    Ok(table.exists(())?)
}

fn has_chunks(folder: &Path) -> io::Result<bool> {
    for entry in fs::read_dir(folder)? {
        let entry = entry?;
        let is_for_chunks = entry.file_name().len() == 2;
        if is_for_chunks && fs::read_dir(entry.path())?.next().is_some() {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Returns the contents that are not whole, neither in `folder` nor in the copy.
fn copy_chunks(
    journal: &Connection,
    folder: &Path,
    store: &Store,
    result: &mut BackedUp,
) -> Result<HashSet<[u8; 32]>, Error> {
    let mut missing = HashSet::new();
    let mut contents = journal.prepare("SELECT content, chunks FROM contents")?;
    let mut rows = contents.query(())?;
    while let Some(row) = rows.next()? {
        let list: Vec<u8> = row.get(1)?;
        for chunk in hashes(&list) {
            if store.has(&chunk)? {
                continue;
            }
            match storage::read(folder, &chunk) {
                Ok(bytes) => {
                    store.put(&bytes)?;
                    result.bytes += u64::try_from(bytes.len()).unwrap_or(u64::MAX);
                }
                Err(error) if is_missing(&error) => _ = missing.insert(row.get(0)?),
                Err(error) => return Err(error.into()),
            }
        }
    }
    Ok(missing)
}

/// Only for the user who makes the backup, because everything can be read in it.
fn make_private(folder: &Path) -> io::Result<()> {
    match DirBuilder::new().mode(0o700).create(folder) {
        Ok(()) => storage::sync_folder(&folder.join("..")),
        Err(error) if error.kind() == ErrorKind::AlreadyExists => Ok(()),
        Err(error) => Err(error),
    }
}

/// What only a backup has, see [`checksum`]. A server that starts with it removes this, because it changes
/// the rest.
pub const REMOVE_CHECKSUM: &str = "DROP TABLE IF EXISTS checksum";

/// Over everything in the database but itself. SQLite does not notice if the disk has changed a name, or if
/// the last entries are missing.
pub fn checksum(database: &Connection) -> rusqlite::Result<Hash> {
    let schema = "SELECT type, name, sql FROM sqlite_schema WHERE name != 'checksum' ORDER BY name";
    let mut questions = vec![schema.to_owned()];
    let mut objects = database.prepare(schema)?;
    for object in objects.query_map((), |row| Ok((row.get(0)?, row.get(1)?)))? {
        let (kind, name): (String, String) = object?;
        if kind == "table" {
            // An index could have another order.
            questions.push(format!("SELECT * FROM {name} NOT INDEXED"));
        }
    }
    let mut hasher = Hasher::new();
    for question in questions {
        let mut question = database.prepare(&question)?;
        let columns = question.column_count();
        let mut rows = question.query(())?;
        while let Some(row) = rows.next()? {
            for column in 0..columns {
                let number: [u8; 8];
                let (kind, bytes) = match row.get_ref(column)? {
                    ValueRef::Null => (0, &[][..]),
                    ValueRef::Integer(value) => {
                        number = value.to_le_bytes();
                        (1, &number[..])
                    }
                    ValueRef::Real(value) => {
                        number = value.to_le_bytes();
                        (2, &number[..])
                    }
                    ValueRef::Text(bytes) => (3, bytes),
                    ValueRef::Blob(bytes) => (4, bytes),
                };
                let len = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
                hasher.update(&[kind]).update(&len.to_le_bytes());
                hasher.update(bytes);
            }
        }
        // The end of the table.
        hasher.update(&[5]);
    }
    Ok(hasher.finalize())
}

/// Writes how the database `from` is now to the file `to`, while others change it, and its [`checksum`].
fn snapshot(from: &Path, to: &Path) -> Result<Connection, Error> {
    match fs::remove_file(to) {
        Err(error) if error.kind() != ErrorKind::NotFound => return Err(error.into()),
        _ => {}
    }
    // SQLite takes a file that is empty.
    let mut only_ours = OpenOptions::new();
    only_ours.write(true).create_new(true).mode(0o600);
    let file = only_ours.open(to)?;
    Connection::open_with_flags(from, OpenFlags::SQLITE_OPEN_READ_ONLY)?
        .execute("VACUUM INTO ?1", [text(to)?])?;
    let copy = Connection::open(to)?;
    // Nobody uses the file if this breaks off.
    copy.pragma_update(None, "journal_mode", "OFF")?;
    copy.execute_batch(REMOVE_CHECKSUM)?;
    let hash = checksum(&copy)?;
    copy.execute_batch("CREATE TABLE checksum (hash BLOB NOT NULL) STRICT")?;
    copy.execute("INSERT INTO checksum VALUES (?1)", [hash.as_bytes()])?;
    file.sync_all()?;
    Ok(copy)
}

/// Fails if `question` finds something in the database `old`, which is `earlier` there.
fn check_follows(new: &Connection, old: &Path, question: &str) -> Result<(), Error> {
    if !old.try_exists()? {
        return Ok(());
    }
    new.execute("ATTACH ?1 AS earlier", [text(old)?])?;
    let is_other = new.prepare(question)?.exists(())?;
    // If somebody has copied it by hand, its last commits can be in a WAL. This puts them into the file.
    new.execute_batch("DETACH earlier")?;
    if is_other {
        let message = format!(
            "{} has something that the server does not have. It stays as it is. If the server is another \
             one or was restored from another backup, choose a new folder",
            old.display()
        );
        return Err(io::Error::other(message).into());
    }
    Ok(())
}

/// Gives `unfinished` its place in the folder `copy`, so that it survives a power failure.
fn replace(unfinished: &Path, copy: &Path, name: &str) -> Result<(), Error> {
    let place = copy.join(name);
    let wal = copy.join(format!("{name}-wal"));
    if wal.try_exists()? {
        // SQLite would take it for a part of the new one.
        let message = format!("another program uses {}", place.display());
        return Err(io::Error::other(message).into());
    }
    fs::rename(unfinished, place)?;
    Ok(storage::sync_folder(copy)?)
}

fn text(path: &Path) -> io::Result<&str> {
    let problem = || io::Error::other(format!("{} is not Unicode", path.display()));
    path.to_str().ok_or_else(problem)
}
