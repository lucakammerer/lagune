//! A server with one account of made-up files, for whoever only wants to look at it. It makes the
//! account itself when its folder is empty.

use std::{
    collections::HashMap,
    fs::{self, File},
    io::{self, ErrorKind},
    path::{Path, PathBuf},
};

use engine::{Content, FileId, Kind, Op};
use protocol::{Batch, Cursor};
use rusqlite::Connection;
use server::{Accounts, Error, Request};

/// Everybody can reach the server, and nobody has to remember this password.
const SHORTEST: usize = 16;

/// How many hours before the first start each device sent its changes. Seven minutes lie between two.
const HOURS: [i64; 3] = [147, 53, 26];

/// Only this program makes something with these names. The first one is locked as long as it fills the
/// second one.
const LOCK: &str = ".demo-lock";
const UNFINISHED: &str = ".demo-unfinished";

/// The accounts in `folder`. If there are none yet, one with this name and password, and with `files`.
/// Otherwise nothing changes, not even the password. Fails if there is anything else in the folder.
pub fn open(folder: &Path, files: &Path, name: &str, password: &str) -> Result<Accounts, Error> {
    if name.is_empty() {
        return Err(io::Error::other("LAGUNE_ACCOUNT is missing: the name of the account").into());
    }
    if password.chars().count() < SHORTEST {
        let message = format!("LAGUNE_PASSWORD is missing or has less than {SHORTEST} characters");
        return Err(io::Error::other(message).into());
    }
    let mut accounts = folder.join("lagune");
    // The name before. What is in there goes on being used.
    let earlier = folder.join("cloud");
    if !accounts.try_exists()? && earlier.try_exists()? {
        accounts = earlier;
    }
    if !accounts.try_exists()? {
        for path in sorted(folder)? {
            // Another start can be at it, and have finished by now.
            if ![&folder.join(LOCK), &folder.join(UNFINISHED), &accounts].contains(&&path) {
                let message = format!("{} is not from this program", path.display());
                return Err(io::Error::other(message).into());
            }
        }
        // The system releases it if the process is killed.
        let lock = File::create(folder.join(LOCK))?;
        lock.lock()?;
        if !accounts.try_exists()? {
            // It gets its name when everything is in it, so nobody ever sees half of the files.
            let new = folder.join(UNFINISHED);
            match fs::remove_dir_all(&new) {
                Err(error) if error.kind() != ErrorKind::NotFound => return Err(error.into()),
                _ => fs::create_dir(&new)?,
            }
            fill(&new, files, name, password)?;
            fs::rename(&new, &accounts)?;
            storage::sync_folder(folder)?;
        }
    }
    Accounts::open(&accounts)
}

/// Each folder in `files` is a device with the changes that it sends, see `demo/SOURCES.md`.
fn fill(folder: &Path, files: &Path, name: &str, password: &str) -> Result<(), Error> {
    let accounts = Accounts::open(folder)?;
    accounts.create(name, password)?;
    let mut ids = HashMap::from([(PathBuf::new(), FileId::ROOT)]);
    let mut cursor = Cursor::START;
    let mut starts = Vec::new();
    for changes in sorted(files)?.into_iter().filter(|path| path.is_dir()) {
        starts.push(cursor.seen);
        // Without the number, which is only for the order.
        let (_, device) = text(&changes)?.split_once(' ').unwrap_or_default();
        let (device, server) = accounts.enter(&accounts.login(name, password, device)?)?;
        let mut batch = Batch::new();
        let mut paths = sorted(&changes)?;
        paths.reverse();
        while let Some(path) = paths.pop() {
            let place = path.strip_prefix(&changes).map_err(io::Error::other)?;
            let known = ids.get(place).copied();
            let mut chunks = Vec::new();
            let kind = if path.is_dir() {
                paths.extend(sorted(&path)?.into_iter().rev());
                if known.is_some() {
                    continue;
                }
                Kind::Folder
            } else {
                let bytes = fs::read(&path)?;
                if bytes.is_empty()
                    && let Some(id) = ids.remove(place)
                {
                    batch.push((Op::Delete { id }, chunks));
                    continue;
                }
                for chunk in storage::chunks(&bytes[..]) {
                    chunks.push(server.store.put(&chunk?)?);
                }
                Kind::File(Content(blake3::hash(&bytes).into()))
            };
            let op = match (known, kind) {
                (Some(id), Kind::File(content)) => Op::Edit { id, content },
                _ => {
                    let mut id = [0; 16];
                    getrandom::fill(&mut id).map_err(io::Error::from)?;
                    let id = FileId(u128::from_ne_bytes(id));
                    ids.insert(place.into(), id);
                    Op::Create {
                        id,
                        parent: ids[place.parent().unwrap_or(Path::new(""))],
                        name: text(&path)?.into(),
                        kind,
                    }
                }
            };
            batch.push((op, chunks));
        }
        let entries = server.handle(&Request {
            device,
            number: 1,
            cursor,
            batch,
        })?;
        cursor = entries
            .iter()
            .fold(cursor, |cursor, entry| cursor.after(entry));
    }
    drop(accounts);

    // All of that happened just now. No request can say otherwise, so this changes the file itself,
    // which nobody else has open.
    let account = sorted(folder)?.into_iter().find(|path| path.is_dir());
    let account = account.ok_or_else(|| io::Error::other("there is no account"))?;
    let database = Connection::open(account.join("journal.sqlite"))?;
    for (start, hours) in starts.into_iter().zip(HOURS) {
        database.execute(
            "UPDATE journal SET time = unixepoch() - ?1 * 3600 + (entry - ?2) * 420 WHERE entry > ?2",
            (hours, start),
        )?;
    }
    Ok(())
}

fn sorted(folder: &Path) -> io::Result<Vec<PathBuf>> {
    let paths = fs::read_dir(folder)?.map(|entry| Ok(entry?.path()));
    let mut paths = paths.collect::<io::Result<Vec<_>>>()?;
    paths.sort();
    Ok(paths)
}

/// The last name in it.
fn text(path: &Path) -> io::Result<&str> {
    let name = path.file_name().and_then(|name| name.to_str());
    name.ok_or_else(|| io::Error::other(format!("{} has no name", path.display())))
}
