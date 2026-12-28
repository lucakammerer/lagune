//! Earlier versions of files. The journal names them all, also those of deleted files. Whoever runs the
//! server may let the content of old ones go, and then they are gone.

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    time::SystemTime,
};

use engine::{Content, FileId, Kind, Op, Tree};
use protocol::{Cursor, Refusal, Version};
use rusqlite::{Connection, OptionalExtension, Row};

use crate::{Error, check_number, random, read, replay};

/// What was in one place.
pub struct History {
    /// How everything is now, and the end of the journal.
    pub tree: Tree,
    pub cursor: Cursor,
    /// The newest first.
    pub versions: Vec<(Version, Content)>,
}

impl History {
    /// Every version of every file that was ever at `path`, until it left. So a file that got there by
    /// a move or a renaming brings its earlier versions along, and so does one whose deletion was undone.
    pub fn read(database: &Connection, path: &str) -> Result<Self, Error> {
        // The last entry after which each of them was there.
        let mut last = BTreeMap::new();
        let (tree, mut cursors) = replay(database, |tree, seen, _| {
            if let Some(id) = find(tree, path) {
                last.insert(id, seen);
            }
        })?;
        let mut current = find(&tree, path);
        if let Some(id) = current {
            last.insert(id, i64::MAX);
        }
        let mut before = database.prepare_cached(
            "SELECT origin.id, origin.entry FROM journal JOIN undone USING (entry)
             JOIN journal AS origin ON origin.entry = undone.origin WHERE journal.id = ?1",
        )?;
        let mut ids: Vec<_> = last.keys().copied().collect();
        while let Some(id) = ids.pop() {
            let row = |row: &Row| Ok((FileId(u128::from_be_bytes(row.get(0)?)), row.get(1)?));
            if let Some((id, entry)) = before.query_row([id.0.to_be_bytes()], row).optional()? {
                let last = last.entry(id).or_insert(0);
                if *last < entry {
                    *last = entry;
                    ids.push(id);
                }
            }
        }

        let mut versions = Vec::new();
        let mut entries = database.prepare_cached(
            "SELECT device, op, id, parent, name, content, entry, time FROM journal
             WHERE content IN (SELECT content FROM contents) ORDER BY entry DESC",
        )?;
        let mut rows = entries.query(())?;
        while let Some(row) = rows.next()? {
            let (device, op) = read(row)?;
            let (number, time): (i64, Option<i64>) = (row.get(6)?, row.get(7)?);
            let Some(content) = op.content() else {
                continue;
            };
            if last.get(&op.id()).is_none_or(|&last| number > last) {
                continue;
            }
            let version = Version {
                number,
                device,
                age: time.map(age),
                is_current: current.take_if(|id| *id == op.id()).is_some(),
            };
            versions.push((version, content));
        }
        Ok(Self {
            tree,
            cursor: cursors.pop().unwrap_or(Cursor::START),
            versions,
        })
    }

    /// What brings the version `number` back to `path`, with the folders that are gone. Nothing if it
    /// is there already.
    pub fn restore(mut self, path: &str, number: i64) -> Result<Vec<Op>, Error> {
        let mut versions = self.versions.into_iter();
        let (_, content) = versions
            .find(|(version, _)| version.number == number)
            .ok_or(Refusal::Op(engine::Error::NotFound))?;
        let mut ops = Vec::new();
        let mut parent = FileId::ROOT;
        let names: Vec<_> = path.split('/').collect();
        for (depth, &name) in (1..).zip(&names) {
            let is_folder = depth < names.len();
            let there = self.tree.at(parent, name);
            let kind = there.and_then(|id| self.tree.get(id)).map(|node| node.kind);
            let op = match (there, kind) {
                (Some(id), _) if is_folder => {
                    parent = id;
                    continue;
                }
                (_, Some(Kind::File(current))) if current == content => break,
                (Some(id), Some(Kind::File(_))) => Op::Edit { id, content },
                _ => Op::Create {
                    id: FileId(u128::from_ne_bytes(random()?)),
                    parent,
                    name: name.into(),
                    kind: if is_folder {
                        Kind::Folder
                    } else {
                        Kind::File(content)
                    },
                },
            };
            // Fails if there is a folder in the place of the file, or the other way round.
            self.tree.apply(&op).map_err(Refusal::Op)?;
            parent = op.id();
            ops.push(op);
        }
        Ok(ops)
    }
}

/// Every content that a file has now or had at `time` or later, in seconds since 1970.
pub fn since(database: &Connection, time: i64) -> Result<HashSet<[u8; 32]>, Error> {
    let mut entries = database.prepare(
        "SELECT device, op, id, parent, name, content, time, entry FROM journal ORDER BY entry",
    )?;
    let mut rows = entries.query(())?;
    let mut seen = 0;
    let (mut current, mut needed) = (HashMap::new(), HashSet::new());
    // The clock may have been wrong for a while, but no entry is older than the one before it.
    let mut latest: Option<i64> = None;
    while let Some(row) = rows.next()? {
        let (_, op) = read(row)?;
        seen += 1;
        // Without the last change of a file, an old version of it would look like the current one.
        check_number(row.get(7)?, seen)?;
        latest = latest.max(row.get(6)?);
        let replaced = match (&op, op.content()) {
            (Op::Delete { id }, _) => current.remove(id),
            (_, Some(Content(content))) => current.insert(op.id(), content),
            _ => None,
        };
        // Without a date nobody knows how old it is.
        if latest.is_none_or(|latest| latest > time) {
            needed.extend(replaced);
        }
    }
    needed.extend(current.into_values());
    Ok(needed)
}

/// The names of `id` and of all folders it is in, separated by `/`. Only the last ones if these are more
/// than `longest` bytes. And whether they are all.
pub fn path(tree: &Tree, id: FileId, longest: usize) -> (String, bool) {
    let (mut names, mut len) = (Vec::new(), 0);
    let mut above = tree.get(id);
    while let Some(node) = above {
        // Without the `/` before the first one.
        if len + node.name.len() > longest {
            break;
        }
        len += node.name.len() + 1;
        names.push(&*node.name);
        above = tree.get(node.parent);
    }
    names.reverse();
    (names.join("/"), above.is_none())
}

/// What users want to know about an entry of the journal. Nothing decides by it. If it undoes a deletion, all
/// is as in the entry that it brings back.
#[derive(Default)]
pub struct Detail {
    /// Of the file, in bytes. `None` for a folder, and for what is older than these numbers.
    pub size: Option<i64>,
    /// In seconds since 1970. `None` if it is older than the dates in the journal.
    pub time: Option<i64>,
    pub device: i64,
    pub entry: i64,
}

/// For [`detail`]. The entry itself is in `journal`.
const DETAIL: &str = "SELECT size, origin.time, origin.device, origin.entry
    FROM journal LEFT JOIN contents USING (content) LEFT JOIN undone ON undone.entry = journal.entry
    JOIN journal AS origin ON origin.entry = coalesce(undone.origin, journal.entry)";

/// About the last content that `id` had when the journal had `seen` entries. A folder has none, so
/// there it is the last entry of its own.
pub fn last_change(database: &Connection, id: FileId, seen: i64) -> rusqlite::Result<Detail> {
    let entry = database
        .prepare_cached(&format!(
            "{DETAIL} WHERE journal.id = ?1 AND journal.entry <= ?2
             ORDER BY journal.content IS NULL, journal.entry DESC LIMIT 1"
        ))?
        .query_row((id.0.to_be_bytes(), seen), detail)
        .optional()?;
    Ok(entry.unwrap_or_default())
}

pub fn of_entry(database: &Connection, entry: i64) -> rusqlite::Result<Detail> {
    database
        .prepare_cached(&format!("{DETAIL} WHERE journal.entry = ?1"))?
        .query_row([entry], detail)
}

fn detail(row: &Row) -> rusqlite::Result<Detail> {
    Ok(Detail {
        size: row.get(0)?,
        time: row.get(1)?,
        device: row.get(2)?,
        entry: row.get(3)?,
    })
}

/// The files whose content changed last, the newest first, but at most `len`. Only those in `tree`, which
/// is how everything was when the journal had `seen` entries. What came back is no change.
pub fn recent(
    database: &Connection,
    tree: &Tree,
    seen: i64,
    len: usize,
) -> rusqlite::Result<Vec<FileId>> {
    let mut entries = database.prepare_cached(
        "SELECT id, entry AS changed FROM journal WHERE content IS NOT NULL AND entry <= ?1
             AND NOT EXISTS (SELECT 1 FROM undone WHERE undone.entry = journal.entry)
         UNION ALL
         SELECT id, origin FROM undone JOIN journal USING (entry)
             WHERE content IS NOT NULL AND entry <= ?1
         ORDER BY changed DESC",
    )?;
    let mut rows = entries.query([seen])?;
    let (mut known, mut files) = (HashSet::new(), Vec::new());
    while files.len() < len
        && let Some(row) = rows.next()?
    {
        let id = FileId(u128::from_be_bytes(row.get(0)?));
        if known.insert(id) && tree.get(id).is_some() {
            files.push(id);
        }
    }
    Ok(files)
}

/// What a file had after this entry, if that gave it a content.
pub fn content(database: &Connection, entry: i64) -> rusqlite::Result<Option<Content>> {
    let content = database
        .prepare_cached("SELECT content FROM journal WHERE entry = ?1")?
        .query_row([entry], |row| row.get::<_, Option<_>>(0))
        .optional()?;
    Ok(content.flatten().map(Content))
}

/// The file at `path`, whose names are separated by `/`.
pub fn find(tree: &Tree, path: &str) -> Option<FileId> {
    let mut names = path.split('/');
    let id = names.try_fold(FileId::ROOT, |parent, name| tree.at(parent, name))?;
    (tree.get(id)?.kind != Kind::Folder).then_some(id)
}

/// Of what happened at `time`. Somebody may have set the clock back since.
pub fn age(time: i64) -> u64 {
    seconds().saturating_sub(time).max(0).unsigned_abs()
}

/// Since 1970.
pub fn seconds() -> i64 {
    let time = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH);
    time.map_or(0, |time| time.as_secs().cast_signed())
}
