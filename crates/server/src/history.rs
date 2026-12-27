//! Earlier versions of files. The journal has them all, also those of deleted files.

use std::{collections::BTreeMap, time::SystemTime};

use engine::{Content, FileId, Kind, Op, Tree};
use protocol::{Cursor, Refusal, Version};
use rusqlite::Connection;

use crate::{Error, random, read, replay};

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
    /// a move or a renaming brings its earlier versions along.
    pub fn read(database: &Connection, path: &str) -> Result<Self, Error> {
        // The last entry after which each of them was there.
        let mut last = BTreeMap::new();
        let (tree, mut cursors) = replay(database, &mut |tree, entry| {
            if let Some(id) = find(tree, path) {
                last.insert(id, entry);
            }
        })?;
        let mut current = find(&tree, path);

        let now = seconds();
        let mut versions = Vec::new();
        let mut entries = database.prepare_cached(
            "SELECT device, op, id, parent, name, content, entry, time FROM journal
             WHERE content IS NOT NULL ORDER BY entry DESC",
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
                // Somebody may have set the clock back.
                age: time.map(|time| now.saturating_sub(time).max(0).unsigned_abs()),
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

/// The file at `path`, whose names are separated by `/`.
fn find(tree: &Tree, path: &str) -> Option<FileId> {
    let mut names = path.split('/');
    let id = names.try_fold(FileId::ROOT, |parent, name| tree.at(parent, name))?;
    (tree.get(id)?.kind != Kind::Folder).then_some(id)
}

/// Since 1970.
pub fn seconds() -> i64 {
    let time = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH);
    time.map_or(0, |time| time.as_secs().cast_signed())
}
