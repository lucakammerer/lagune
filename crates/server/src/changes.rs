//! What a browser changes. It keeps no journal, so it cannot say what everything was like, as a device
//! does. Instead it says what its user has seen, and nothing else is ever undone.

use blake3::Hash;
use engine::{Content, FileId, Kind, Op, Tree};
use protocol::{Batch, Cursor, Refusal};
use rusqlite::{Connection, OptionalExtension};

use crate::{Error, Note, Request, Server, is_retired, lock, next_number, refuse_foreign};

/// How everything is at the moment of a change. Nobody else changes anything meanwhile.
pub struct Now<'a> {
    pub tree: &'a Tree,
    /// As in [`crate::Journal`].
    pub cursors: &'a [Cursor],
    pub database: &'a Connection,
}

impl Now<'_> {
    pub fn end(&self) -> Cursor {
        self.cursors.last().copied().unwrap_or(Cursor::START)
    }

    /// If `answer` refused it, the tree would be made anew from the whole journal every time.
    fn check(&self, op: &Op) -> Result<(), Refusal> {
        self.tree.check(op).map_err(Refusal::Op)?;
        refuse_foreign(op)
    }

    /// Fails if another device has done anything to one of `ids` that the browser had not seen.
    pub fn is_seen(&self, ids: &[FileId], seen: Cursor, device: i64) -> Result<(), Error> {
        let known = usize::try_from(seen.seen);
        // Otherwise the server was restored from a backup since, so nobody knows what was seen.
        if known.ok().and_then(|known| self.cursors.get(known)) != Some(&seen) {
            return Err(Error::Changed);
        }
        if seen == self.end() {
            return Ok(());
        }
        let mut later = self.database.prepare_cached(
            "SELECT 1 FROM journal WHERE id = ?1 AND entry > ?2 AND device != ?3",
        )?;
        for id in ids {
            if later.exists((id.0.to_be_bytes(), seen.seen, device))? {
                return Err(Error::Changed);
            }
        }
        Ok(())
    }

    /// Where the journal was after this device deleted it. Then the answer to a first try was lost.
    fn deletion(&self, id: FileId, device: i64) -> rusqlite::Result<Option<Cursor>> {
        let last: Option<(i64, String, i64)> = self
            .database
            .prepare_cached(
                "SELECT device, op, entry FROM journal WHERE id = ?1 ORDER BY entry DESC LIMIT 1",
            )?
            .query_row([id.0.to_be_bytes()], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?))
            })
            .optional()?;
        let ours = last.filter(|(other, op, _)| *other == device && op == "delete");
        let entry = ours.and_then(|(.., entry)| usize::try_from(entry).ok());
        Ok(entry.and_then(|entry| self.cursors.get(entry).copied()))
    }
}

impl Server {
    /// Creates a file or a folder. That undoes nothing: the id is new, and a name that is taken is
    /// refused. Unless the same is there already: then the answer to a first try was lost, and a browser
    /// may even repeat that by itself.
    pub(crate) fn create(&self, device: i64, op: Op, chunks: Vec<Hash>) -> Result<(), Error> {
        self.change(device, vec![(op, chunks)], |batch, now| {
            if is_there(now.tree, &batch[0].0) {
                return Ok(Batch::new());
            }
            now.check(&batch[0].0)?;
            Ok(batch)
        })?;
        Ok(())
    }

    /// Gives a file a new version. Nothing if that is the current one already.
    pub(crate) fn replace(
        &self,
        device: i64,
        id: FileId,
        seen: Cursor,
        content: Content,
        chunks: Vec<Hash>,
    ) -> Result<(), Error> {
        let batch = vec![(Op::Edit { id, content }, chunks)];
        self.change(device, batch, |batch, now| {
            now.check(&batch[0].0)?;
            let node = now.tree.get(id);
            if node.is_some_and(|node| node.kind == Kind::File(content)) {
                return Ok(Batch::new());
            }
            now.is_seen(&[id], seen, device)?;
            Ok(batch)
        })?;
        Ok(())
    }

    /// Moves, renames or both. Nothing if it is there already.
    pub(crate) fn relocate(
        &self,
        device: i64,
        id: FileId,
        parent: FileId,
        name: String,
        seen: Cursor,
    ) -> Result<(), Error> {
        self.change(device, Batch::new(), |_, now| {
            let node = now
                .tree
                .get(id)
                .ok_or(Refusal::Op(engine::Error::NotFound))?;
            if (node.parent, &node.name) == (parent, &name) {
                return Ok(Batch::new());
            }
            now.is_seen(&[id], seen, device)?;
            let op = Op::Move { id, parent, name };
            now.check(&op)?;
            Ok(vec![(op, Vec::new())])
        })?;
        Ok(())
    }

    /// Deletes a file or a folder with everything in it. The result is for [`Server::undelete`].
    pub(crate) fn delete(&self, device: i64, id: FileId, seen: Cursor) -> Result<Cursor, Error> {
        let mut before = None;
        let end = self.change(device, Batch::new(), |_, now| {
            if now.tree.get(id).is_none() {
                before = now.deletion(id, device)?;
                return match before {
                    Some(_) => Ok(Batch::new()),
                    None => Err(Refusal::Op(engine::Error::NotFound).into()),
                };
            }
            // Every folder is before what is in it.
            let mut ids = vec![id];
            let mut looked_into = 0;
            while let Some(&folder) = ids.get(looked_into) {
                ids.extend(now.tree.children(folder).map(|(child, _)| child));
                looked_into += 1;
            }
            now.is_seen(&ids, seen, device)?;
            let deletions = ids.into_iter().rev().map(|id| Op::Delete { id });
            Ok(deletions.map(|op| (op, Vec::new())).collect())
        })?;
        Ok(before.unwrap_or(end))
    }

    /// `plan` says what to do in the end, all of it or nothing, and has checked that this is possible. It
    /// gets `batch`, whose files are there then. Returns the end of the journal after that.
    fn change(
        &self,
        device: i64,
        batch: Batch,
        plan: impl FnOnce(Batch, &Now) -> Result<Batch, Error>,
    ) -> Result<Cursor, Error> {
        // As in `handle`. Only a revocation stops it.
        let _held = self.hold(&batch);
        let sizes = self.verify(&batch, device, i64::MAX)?;
        let mut journal = lock(&self.journal);
        if is_retired(&journal.database, device)? {
            return Err(Refusal::Denied.into());
        }
        let now = journal.now()?;
        let batch = plan(batch, &now)?;
        if batch.is_empty() {
            return Ok(now.end());
        }
        let request = Request {
            device,
            number: next_number(now.database, device)?,
            cursor: now.end(),
            batch,
        };
        let _reserved = self.reserve(&request.batch)?;
        journal.check_quota(&request, false)?;
        let note = match request.batch.last() {
            Some((Op::Delete { .. }, _)) => Note::Deletion,
            _ => Note::Nothing,
        };
        journal.apply(&request, &sizes, note)?;
        Ok(journal.now()?.end())
    }
}

/// Whether somebody has created the same file already, or the browser this very folder.
fn is_there(tree: &Tree, op: &Op) -> bool {
    let Op::Create {
        id,
        parent,
        name,
        kind,
    } = op
    else {
        return false;
    };
    let there = tree.at(*parent, name);
    there.is_some_and(|there| {
        let is_same = tree.get(there).is_some_and(|node| node.kind == *kind);
        is_same && (*kind != Kind::Folder || there == *id)
    })
}
