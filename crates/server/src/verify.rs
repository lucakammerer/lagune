//! Looks for what the disk has lost, in the folder of a server or in a backup. Changes nothing in it.

use std::{
    collections::{HashMap, HashSet},
    fs, io, iter,
    path::Path,
};

use blake3::Hash;
use engine::{Content, FileId, Kind, Op, Tree};
use rusqlite::{Connection, OpenFlags};

use crate::{
    Error,
    backup::{checksum, has_journal},
    hashes,
    history::path,
    is_missing, replay,
};

/// What [`verify`] has read.
#[derive(Default)]
pub struct Verified {
    pub accounts: usize,
    pub bytes: u64,
    /// How often it has called `say`.
    pub problems: usize,
}

/// How many contents it reads at once from the journal, so that it does not hold up a server.
const AT_ONCE: usize = 500;

/// Reads every chunk that a version of a file needs, and calls `say` for every version that is not whole any
/// more, and for everything else that is wrong. `folder` has the accounts, and a server may use it.
pub fn verify(folder: &Path, mut say: impl FnMut(String)) -> Result<Verified, Error> {
    // Before the accounts: somebody can make one meanwhile, and nobody uses it before it is among them.
    let mut used = Vec::new();
    for entry in fs::read_dir(folder)? {
        let place = entry?.path();
        if place.join("journal.sqlite").is_file() {
            used.push(place);
        }
    }
    let accounts = open(&folder.join("accounts.sqlite"))?;
    let mut problems = 0;
    if !is_as_written(&accounts)? {
        problems += 1;
        say("the list of accounts is not as the backup has written it".into());
    }
    let accounts: Vec<(String, String)> = accounts
        .prepare("SELECT id, name FROM accounts ORDER BY name")?
        .query_map((), |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<Result<_, _>>()?;
    let mut result = Verified::default();
    for (id, name) in &accounts {
        let mut say = |problem: String| {
            problems += 1;
            say(format!("{name:?}: {problem}"));
        };
        // One that is damaged says nothing about the others.
        match verify_account(&folder.join(id), &mut say) {
            Ok(bytes) => result.bytes += bytes,
            Err(Error::Storage(error)) => say(error.to_string()),
            Err(Error::Database(error)) => say(format!("cannot read its journal: {error}")),
            Err(error) => return Err(error),
        }
    }
    for place in used {
        if !accounts.iter().any(|(id, _)| place.ends_with(id)) {
            problems += 1;
            say(format!(
                "nobody knows whose files are in {place:?}. A backup that runs or was stopped can leave \
                 this, and the next one puts it right"
            ));
        }
    }
    (result.accounts, result.problems) = (accounts.len(), problems);
    Ok(result)
}

/// How many bytes it has read.
fn verify_account(folder: &Path, say: &mut dyn FnMut(String)) -> Result<u64, Error> {
    if !has_journal(folder)? {
        // The first use makes the lock and then the journal.
        if folder.join("lock").try_exists()? || !folder.try_exists()? {
            say(format!(
                "there is no journal in {folder:?}. That is right only if nobody has ever used the \
                 account"
            ));
        }
        return Ok(0);
    }
    let mut journal = open(&folder.join("journal.sqlite"))?;
    if !is_as_written(&journal)? {
        say("its journal is not as the backup has written it".into());
    }
    // How long each one is that is whole. Many versions can have the same.
    let mut chunks = HashMap::new();
    let mut broken = Vec::new();
    let mut last = Vec::new();
    loop {
        let contents = next_contents(&journal, &last)?;
        let Some((content, ..)) = contents.last() else {
            break;
        };
        last = content.to_vec();
        for content in contents {
            if !is_whole(folder, &content, &mut chunks)? {
                broken.push(content);
            }
        }
    }

    // A server can have let some of them go meanwhile, and then they are not in the journal any more. Or a
    // device has sent them again.
    let mut still = Vec::new();
    for content in broken {
        if !is_whole(folder, &content, &mut chunks)? {
            still.push(content.0);
        }
    }
    let journal = journal.transaction()?;
    let mut is_there = journal.prepare("SELECT 1 FROM contents WHERE content = ?1")?;
    let mut lost = HashSet::new();
    for content in still {
        if is_there.exists([content])? {
            lost.insert(content);
        }
    }
    let mut without_list = journal.prepare(
        "SELECT DISTINCT content FROM journal WHERE content IS NOT NULL
         AND content NOT IN (SELECT content FROM contents) AND content NOT IN (SELECT content FROM gone)",
    )?;
    for content in without_list.query_map((), |row| row.get(0))? {
        lost.insert(content?);
    }
    // Both are written in one step.
    let without_entry: i64 = journal.query_row(
        "SELECT count(*) FROM contents
         WHERE content NOT IN (SELECT content FROM journal WHERE content IS NOT NULL)",
        (),
        |row| row.get(0),
    )?;
    if without_entry > 0 {
        say(format!(
            "its journal has lost entries: nothing names {without_entry} of the contents"
        ));
    }
    name_versions(&journal, &lost, say)?;
    Ok(chunks.into_values().sum())
}

/// A row of `contents`: the hash, the chunks and the size.
type Row = ([u8; 32], Vec<u8>, Option<i64>);

/// The next ones after `last`.
fn next_contents(journal: &Connection, last: &[u8]) -> rusqlite::Result<Vec<Row>> {
    let mut contents = journal.prepare_cached(&format!(
        "SELECT content, chunks, size FROM contents WHERE content > ?1 ORDER BY content LIMIT {AT_ONCE}"
    ))?;
    let row = |row: &rusqlite::Row| Ok((row.get(0)?, row.get(1)?, row.get(2)?));
    contents.query_map([last], row)?.collect()
}

/// `known` has the length of the chunks that are whole, and gets those that this reads.
fn is_whole(
    folder: &Path,
    (content, chunks, size): &Row,
    known: &mut HashMap<Hash, u64>,
) -> io::Result<bool> {
    let mut whole = 0;
    for chunk in hashes(chunks) {
        if let Some(len) = known.get(&chunk) {
            whole += len;
            continue;
        }
        let len = match storage::read(folder, &chunk) {
            Ok(bytes) => u64::try_from(bytes.len()).unwrap_or(u64::MAX),
            Err(error) if is_missing(&error) => return Ok(false),
            Err(error) => return Err(error),
        };
        known.insert(chunk, len);
        whole += len;
    }
    Ok(match size {
        Some(size) => size.unsigned_abs() == whole,
        None => (whole == 0) == (blake3::hash(b"") == *content),
    })
}

/// Says which versions have one of the contents in `lost`, the newest first, with the number that
/// `lagune versions` gives them.
fn name_versions(
    journal: &Connection,
    lost: &HashSet<[u8; 32]>,
    say: &mut dyn FnMut(String),
) -> Result<(), Error> {
    let mut versions = Vec::new();
    // This also fails if an entry is missing, so it is done if nothing is lost too.
    let (now, _) = replay(journal, |tree, seen, (_, op)| {
        if let Some(Content(content)) = op.content()
            && lost.contains(&content)
        {
            versions.push((seen + 1, op.id(), content, path_after(tree, op)));
        }
    })?;
    let mut current = HashSet::new();
    for (number, id, content, path) in versions.into_iter().rev() {
        let kind = now.get(id).map(|node| node.kind);
        let is_current = kind == Some(Kind::File(Content(content))) && current.insert(id);
        let (path, note) = match is_current {
            true => (path_of(&now, id), ", as it is now,"),
            false => (path, ""),
        };
        say(format!(
            "{path:?}, version {number}{note} is not whole any more"
        ));
    }
    Ok(())
}

/// Where the file is that `op` gives a content, if `tree` is from before it.
fn path_after(tree: &Tree, op: &Op) -> String {
    match op {
        Op::Create { parent, name, .. } => {
            let folder = Some(path_of(tree, *parent)).filter(|path| !path.is_empty());
            let names: Vec<_> = folder.into_iter().chain(iter::once(name.clone())).collect();
            names.join("/")
        }
        _ => path_of(tree, op.id()),
    }
}

fn path_of(tree: &Tree, id: FileId) -> String {
    path(tree, id, usize::MAX).0
}

/// False if something in the database of a backup has changed since. That of a server has no checksum.
fn is_as_written(database: &Connection) -> Result<bool, Error> {
    // Only a server makes a WAL, and those until 0.1.1 leave the checksum there.
    let mode: String = database.query_row("PRAGMA journal_mode", (), |row| row.get(0))?;
    if mode == "wal" {
        return Ok(true);
    }
    // A server can start with it meanwhile.
    let unchanged = database.unchecked_transaction()?;
    let Ok(mut stored) = unchanged.prepare("SELECT hash FROM checksum") else {
        return Ok(true);
    };
    let stored: [u8; 32] = stored.query_row((), |row| row.get(0))?;
    Ok(checksum(&unchanged)? == stored)
}

/// Fails if SQLite finds a mistake in it.
fn open(place: &Path) -> Result<Connection, Error> {
    let database = Connection::open_with_flags(place, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let answer: String = database.query_row("PRAGMA integrity_check(1)", (), |row| row.get(0))?;
    if answer != "ok" {
        let message = format!("{} is damaged: {answer}", place.display());
        return Err(io::Error::other(message).into());
    }
    Ok(database)
}
