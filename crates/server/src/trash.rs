//! What was deleted together, and how it comes back whole. The journal has every deletion as one entry for
//! each file and folder, and nothing else of it is stored but where those of a browser begin.

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    rc::Rc,
};

use blake3::Hasher;
use engine::{Content, FileId, Kind, Op, Tree};
use protocol::{Batch, Cursor, Deleted, Refusal};
use rusqlite::{Connection, OptionalExtension};

use crate::{
    Error, Note, Request, Server, hashes,
    history::{age, find, path},
    is_retired, lock, next_number, random, refuse_foreign, replay,
};

/// A device deletes a folder in one request for each file, so nothing else says that these belong together.
/// But there is never more than this between two of them in the folder, in seconds.
const PAUSE: i64 = 60;

/// How many of the longest paths there can be in one list. That is 32 MB for a browser, and as much again
/// for the folders that the files were in.
const PATHS: usize = 8 * 1024;

/// In bytes, in an answer.
const LONGEST_PATH: usize = 4096;

/// A file or a folder at the moment when it was deleted.
struct Removed {
    entry: i64,
    device: i64,
    time: Option<i64>,
    id: FileId,
    parent: FileId,
    name: String,
    kind: Kind,
    /// The entry with its last content. Of a folder it is the last one.
    version: Option<i64>,
    /// The path of the folder it was in, only once for all that were there. `None` if the whole path is longer
    /// than was asked for, or if later ones needed the memory, see [`PATHS`].
    folder: Option<Rc<str>>,
    /// What was directly in this folder and went with it, in [`Trash::all`].
    parts: Vec<usize>,
    /// Whether it went with the folder it was in.
    is_part: bool,
    /// Whether a computer put another file in its place at once, as many programs do when they save.
    is_replaced: bool,
}

impl Removed {
    /// In [`Trash::last`].
    fn key(&self) -> (FileId, bool) {
        (self.id, self.kind == Kind::Folder)
    }

    fn path(&self) -> Option<String> {
        let folder = self.folder.as_deref()?;
        let slash = if folder.is_empty() { "" } else { "/" };
        Some(format!("{folder}{slash}{}", self.name))
    }
}

/// What a device has deleted in a folder that is still there, without a pause.
#[derive(Default)]
struct Run {
    /// Of the last deletion in this folder or in one below it.
    time: Option<i64>,
    /// What was directly in it, in [`Trash::all`].
    parts: Vec<usize>,
}

/// Everything that was ever deleted, and how everything is now.
struct Trash {
    tree: Tree,
    cursors: Vec<Cursor>,
    /// The first one that was deleted comes first.
    all: Vec<Removed>,
    /// The last deletion of everything that is not there now, in `all`. A folder with the id of a file is
    /// not that file.
    last: HashMap<(FileId, bool), usize>,
}

impl Trash {
    /// Without paths of more than `longest` bytes, see [`deletions`].
    fn read(database: &Connection, longest: usize) -> Result<Self, Error> {
        let mut times = database.prepare("SELECT entry, time FROM journal WHERE op = 'delete'")?;
        let times = times.query_map((), |row| Ok((row.get(0)?, row.get(1)?)))?;
        let times: HashMap<i64, Option<i64>> = times.collect::<Result<_, _>>()?;
        let mut starts = database.prepare("SELECT first FROM deletions")?;
        let starts = starts.query_map((), |row| row.get(0))?;
        let starts: HashSet<i64> = starts.collect::<Result<_, _>>()?;

        let mut all: Vec<Removed> = Vec::new();
        let mut folders: HashSet<Rc<str>> = HashSet::new();
        let (mut held, mut oldest) = (0, 0);
        let (mut last, mut versions) = (HashMap::new(), HashMap::new());
        let mut runs: HashMap<i64, HashMap<FileId, Run>> = HashMap::new();
        let (tree, cursors) = replay(database, |tree, seen, (device, op)| {
            let (id, entry) = (op.id(), seen + 1);
            let is_folder = match op {
                Op::Create { kind, .. } => *kind == Kind::Folder,
                _ => tree.get(id).is_some_and(|it| it.kind == Kind::Folder),
            };
            if op.content().is_some() || is_folder && !matches!(op, Op::Delete { .. }) {
                versions.insert(id, entry);
            }
            if let Op::Create { parent, name, .. } | Op::Move { parent, name, .. } = op
                && let Some(before) = all.last_mut()
                && (before.entry, before.device) == (seen, *device)
                && (before.parent, &before.name) == (*parent, name)
            {
                // Computers send the two together. A browser deletes only what its user wants to be gone.
                before.is_replaced = !is_folder && !starts.contains(&seen);
            }
            if let Op::Create { kind, .. } = op {
                // A conflict can bring something back with its id.
                last.remove(&(id, *kind == Kind::Folder));
            }
            let (Op::Delete { .. }, Some(node)) = (op, tree.get(id)) else {
                return;
            };
            let time = times.get(&entry).copied().flatten();
            let runs = runs.entry(*device).or_default();
            if starts.contains(&entry) {
                runs.clear();
            }
            let mut folder = Some(id);
            while let Some(id) = folder {
                if let Some(run) = runs.get_mut(&id) {
                    let pause = time.zip(run.time).map(|(now, before)| now - before);
                    // If the clock was changed or is not known, nobody knows how long it was.
                    if !pause.is_some_and(|pause| (0..=PAUSE).contains(&pause)) {
                        run.parts.clear();
                    }
                    run.time = time;
                }
                folder = tree.get(id).map(|node| node.parent);
            }
            // Something with the same id or name can have been there before. That one was deleted alone.
            let mut names = HashSet::new();
            let mut parts = runs.remove(&id).unwrap_or_default().parts;
            parts.reverse();
            parts.retain(|&part| {
                let removed = &all[part];
                last.get(&removed.key()) == Some(&part) && names.insert(removed.name.clone())
            });
            for &part in &parts {
                all[part].is_part = true;
            }
            if node.parent != FileId::ROOT {
                let run = runs.entry(node.parent).or_default();
                run.time = time;
                run.parts.push(all.len());
            }
            last.insert((id, node.kind == Kind::Folder), all.len());
            let (folder, is_whole) = path(tree, node.parent, longest);
            let is_whole = is_whole && folder.len() + 1 + node.name.len() <= longest;
            let folder = is_whole.then(|| {
                folders.get(&*folder).cloned().unwrap_or_else(|| {
                    held += folder.len();
                    let folder: Rc<str> = folder.into();
                    folders.insert(folder.clone());
                    folder
                })
            });
            all.push(Removed {
                entry,
                device: *device,
                time,
                id,
                parent: node.parent,
                name: node.name.clone(),
                kind: node.kind,
                version: versions.get(&id).copied(),
                folder,
                parts,
                is_part: false,
                is_replaced: false,
            });
            while held > longest.saturating_mul(PATHS) {
                // The other one is in `folders`.
                if let Some(folder) = all[oldest].folder.take()
                    && Rc::strong_count(&folder) == 2
                {
                    held -= folder.len();
                    folders.remove(&folder);
                }
                oldest += 1;
            }
        })?;
        Ok(Self {
            tree,
            cursors,
            all,
            last,
        })
    }

    /// It and all that went with it. Every folder is before what was in it.
    fn whole(&self, index: usize) -> Vec<usize> {
        let mut whole = vec![index];
        let mut looked_into = 0;
        while let Some(&folder) = whole.get(looked_into) {
            whole.extend(&self.all[folder].parts);
            looked_into += 1;
        }
        whole
    }

    /// Names the deletion. Nobody can have it who has not seen that.
    fn deletion(&self, index: usize) -> Cursor {
        usize::try_from(self.all[index].entry)
            .ok()
            .and_then(|entry| self.cursors.get(entry).copied())
            .unwrap_or(Cursor::START)
    }

    /// Where `index` was: a folder that is there in `tree`, and those in it that are not, with the id that
    /// each has if it came back together with that folder. `None` if something was deleted since this was
    /// read.
    fn place(&self, tree: &Tree, index: usize) -> Option<(FileId, Vec<(usize, FileId)>)> {
        let (mut folder, mut gone) = (self.all[index].parent, Vec::new());
        let is_there = |id: &FileId| tree.get(*id).is_some_and(|it| it.kind == Kind::Folder);
        while folder != FileId::ROOT && !is_there(&folder) {
            let index = *self.last.get(&(folder, true))?;
            let deletion = self.deletion(index);
            // It can have come back, under another name by now, and be gone again.
            let back = [new_id(deletion, folder), made_id(deletion, folder)];
            let was_there = |id: &&FileId| self.last.contains_key(&(**id, true));
            let back = back
                .iter()
                .find(|id| is_there(id))
                .or(back.iter().find(was_there));
            if let Some(back) = back {
                folder = *back;
                for (_, id) in &mut gone {
                    *id = new_id(deletion, *id);
                }
            } else {
                gone.push((index, folder));
                folder = self.all[index].parent;
            }
        }
        gone.reverse();
        Some((folder, gone))
    }
}

/// What comes back has new ids, or a device that was away could not tell that it was ever deleted. They are
/// always the same for one deletion. So if somebody asks twice, the journal knows them already.
fn new_id(deletion: Cursor, id: FileId) -> FileId {
    let mut hasher = Hasher::new();
    hasher.update(deletion.check.as_bytes());
    hasher.update(&id.0.to_be_bytes());
    let mut new = [0; 16];
    hasher.finalize_xof().fill(&mut new);
    FileId(u128::from_be_bytes(new))
}

/// Of a folder that is made anew for something that was in it. So the next thing that was in it finds it,
/// whatever it is called then.
fn made_id(deletion: Cursor, id: FileId) -> FileId {
    new_id(deletion, new_id(deletion, id))
}

fn is_known(database: &Connection, id: FileId) -> rusqlite::Result<bool> {
    database
        .prepare_cached("SELECT 1 FROM journal WHERE id = ?1")?
        .exists([id.0.to_be_bytes()])
}

/// A folder that is gone, with everything that went with it.
pub struct DeletedFolder {
    pub deletion: Cursor,
    pub path: String,
    pub files: usize,
    /// Of all files, in bytes. `None` if one is older than these numbers.
    pub size: Option<i64>,
    pub device: i64,
    pub age: Option<u64>,
}

/// The newest first.
#[derive(Default)]
pub struct Deletions {
    /// Every one that is gone and can be restored, with the name of its own deletion, and with the folder it
    /// went with, if that is in `folders`.
    pub files: Vec<(Deleted, Cursor, Option<usize>)>,
    /// Those that can come back whole.
    pub folders: Vec<DeletedFolder>,
    /// How many files are not in the list, because their path is too long, or all of them together.
    pub left_out: usize,
}

/// Of a folder that was deleted, while its files are counted.
struct Count {
    files: usize,
    size: Option<i64>,
    /// Whether every content is still there.
    is_whole: bool,
    /// Whether anything of it can be missed.
    is_missed: bool,
    came_back: bool,
}

/// Everything that is gone, where it was last. Of the same path there can be several, and there can be another
/// file by now. Only what is the same as that one or as a later one is left out, and what a program replaced:
/// that is an earlier version.
///
/// Leaves out what has a path of more than `longest` bytes. A few thousand files, each in a folder of the one
/// before, would need all memory otherwise. If all paths in the list have more than [`PATHS`] times as many
/// together, it leaves out what was deleted first.
pub fn deletions(database: &Connection, longest: usize) -> Result<Deletions, Error> {
    let trash = Trash::read(database, longest)?;
    let mut folder_of = vec![None; trash.all.len()];
    let mut counts = BTreeMap::new();
    for (index, removed) in trash.all.iter().enumerate() {
        if removed.is_part || removed.kind != Kind::Folder {
            continue;
        }
        for part in trash.whole(index) {
            folder_of[part] = Some(index);
        }
        let count = Count {
            files: 0,
            size: Some(0),
            is_whole: true,
            is_missed: false,
            came_back: is_known(database, new_id(trash.deletion(index), removed.id))?,
        };
        counts.insert(index, count);
    }

    let mut deletions = Deletions::default();
    let mut sizes = database.prepare_cached(
        "SELECT size FROM journal JOIN contents USING (content) WHERE entry = ?1",
    )?;
    // What is there now, or is in the list already, by its folder and its name.
    let mut paths: HashMap<(&str, &str), HashSet<[u8; 32]>> = HashMap::new();
    let (mut len, mut left_out) = (0, HashSet::new());
    for (index, removed) in trash.all.iter().enumerate().rev() {
        let name = &*removed.name;
        let (Kind::File(Content(content)), Some(version)) = (removed.kind, removed.version) else {
            continue;
        };
        let mut count = folder_of[index].and_then(|folder| counts.get_mut(&folder));
        if count.as_ref().is_some_and(|count| count.came_back) {
            continue;
        }
        let size: Option<Option<i64>> = sizes.query_row([version], |row| row.get(0)).optional()?;
        if let Some(count) = &mut count {
            count.files += 1;
            count.size = count.size.zip(size.flatten()).map(|(all, one)| all + one);
            count.is_whole &= size.is_some();
        }
        if size.is_none() || trash.last.get(&removed.key()) != Some(&index) {
            continue;
        }
        let deletion = trash.deletion(index);
        if is_known(database, new_id(deletion, removed.id))? {
            continue;
        }
        if let (Some(folder), Some(path)) = (&removed.folder, removed.path()) {
            let later = paths.entry((&**folder, name));
            let later = later.or_insert_with(|| {
                let there = find(&trash.tree, &path).and_then(|id| trash.tree.get(id));
                let content = there.and_then(|there| match there.kind {
                    Kind::File(Content(content)) => Some(content),
                    Kind::Folder => None,
                });
                content.into_iter().collect()
            });
            if removed.is_replaced && !later.is_empty() || !later.insert(content) {
                continue;
            }
            len += path.len();
            if len <= longest.saturating_mul(PATHS) {
                let deleted = Deleted {
                    path,
                    version,
                    device: removed.device,
                    age: removed.time.map(age),
                };
                deletions.files.push((deleted, deletion, folder_of[index]));
            } else {
                deletions.left_out += 1;
            }
        } else if removed.is_replaced || !left_out.insert((removed.parent, name, content)) {
            // Nearly always there is a later one, and nobody would miss this.
            continue;
        } else {
            deletions.left_out += 1;
        }
        if let Some(count) = count {
            count.is_missed = true;
        }
    }

    let (mut len, mut places) = (0, HashMap::new());
    for (index, count) in counts.into_iter().rev() {
        let removed = &trash.all[index];
        let (Some(folder), Some(path)) = (&removed.folder, removed.path()) else {
            continue;
        };
        if !count.is_whole || count.came_back {
            continue;
        }
        // Programs make and delete the same folder again and again.
        let key = (&**folder, &*removed.name);
        let is_new = paths.insert(key, HashSet::new()).is_none();
        let is_there = || {
            let mut names = path.split('/');
            let at = names.try_fold(FileId::ROOT, |parent, name| trash.tree.at(parent, name));
            at.is_some()
        };
        if count.is_missed || count.files == 0 && is_new && !is_there() {
            len += path.len();
            if len > longest.saturating_mul(PATHS) {
                break;
            }
            places.insert(index, deletions.folders.len());
            deletions.folders.push(DeletedFolder {
                deletion: trash.deletion(index),
                path,
                files: count.files,
                size: count.size,
                device: removed.device,
                age: removed.time.map(age),
            });
        }
    }
    for (.., folder) in &mut deletions.files {
        *folder = folder.and_then(|index| places.get(&index).copied());
    }
    Ok(deletions)
}

/// What one deletion took away.
pub(crate) struct Undeletion {
    trash: Trash,
    /// The file or folder that was deleted, in `trash`.
    index: usize,
    /// Its new id.
    id: FileId,
    files: usize,
    /// The first one still has its old place. Empty if it came back already.
    batch: Batch,
    sizes: Vec<Option<u64>>,
    /// Of each in `batch`, see [`Note::Undo`].
    origins: Vec<Option<i64>>,
}

/// What came back, in a tree that has it.
pub(crate) struct Undeleted {
    pub tree: Tree,
    pub id: FileId,
    pub files: usize,
    /// How many of the folders above were gone too, and were made anew.
    pub made: usize,
}

impl Server {
    /// Brings back everything that `deletion` took away, or nothing. To the devices this is like new files.
    /// Nothing if it came back before. It goes where it was, unless its user wants another place.
    ///
    /// Unlike [`Server::restore`], this does not read the files: the journal has had them all the time, and
    /// that could take hours.
    pub(crate) fn undelete(
        &self,
        device: i64,
        deletion: Cursor,
        parent: Option<FileId>,
        name: Option<&str>,
    ) -> Result<Undeleted, Error> {
        loop {
            let undeletion = self.find_deletion(deletion)?;
            if let Some(done) = self.bring_back(device, undeletion, parent, name)? {
                return Ok(done);
            }
        }
    }

    /// The first step, while nobody has to wait.
    pub(crate) fn find_deletion(&self, deletion: Cursor) -> Result<Undeletion, Error> {
        self.read_history(|database| {
            let trash = Trash::read(database, 0)?;
            let known = usize::try_from(deletion.seen).ok();
            if known.and_then(|seen| trash.cursors.get(seen)) != Some(&deletion) {
                // The server was restored from a backup since.
                return Err(Error::Changed);
            }
            let index = trash
                .all
                .binary_search_by_key(&deletion.seen, |removed| removed.entry)
                .map_err(|_| Refusal::Op(engine::Error::NotFound))?;
            let whole = trash.whole(index);
            let id = new_id(deletion, trash.all[index].id);
            let is_file = |&&part: &&usize| trash.all[part].kind != Kind::Folder;
            let files = whole.iter().filter(is_file).count();
            let (mut batch, mut sizes, mut origins) = (Batch::new(), Vec::new(), Vec::new());
            if !is_known(database, id)? {
                let mut contents =
                    database.prepare("SELECT chunks, size FROM contents WHERE content = ?1")?;
                let mut missing = 0;
                for part in whole {
                    let removed = &trash.all[part];
                    let mut chunks = Vec::new();
                    if let Kind::File(Content(content)) = removed.kind {
                        let row = |row: &rusqlite::Row| {
                            Ok((row.get::<_, Vec<u8>>(0)?, row.get::<_, Option<i64>>(1)?))
                        };
                        let Some((stored, size)) = contents.query_row([content], row).optional()?
                        else {
                            missing += 1;
                            continue;
                        };
                        chunks = hashes(&stored).collect();
                        sizes.push(size.map(i64::unsigned_abs));
                    }
                    let is_root = part == index;
                    let op = Op::Create {
                        id: new_id(deletion, removed.id),
                        parent: if is_root {
                            removed.parent
                        } else {
                            new_id(deletion, removed.parent)
                        },
                        name: removed.name.clone(),
                        kind: removed.kind,
                    };
                    batch.push((op, chunks));
                    origins.push(removed.version);
                }
                if missing > 0 {
                    return Err(Error::Gone(missing));
                }
            }
            Ok(Undeletion {
                trash,
                index,
                id,
                files,
                batch,
                sizes,
                origins,
            })
        })
    }

    /// The second one. `None` if somebody deleted a folder above in between, so that nobody knows where it
    /// was.
    pub(crate) fn bring_back(
        &self,
        device: i64,
        undeletion: Undeletion,
        parent: Option<FileId>,
        name: Option<&str>,
    ) -> Result<Option<Undeleted>, Error> {
        let Undeletion {
            trash,
            index,
            id,
            files,
            batch,
            sizes,
            origins,
        } = undeletion;
        // From now on none of the chunks goes. The collection can have been faster.
        let _held = self.hold(&batch);
        let mut known = HashMap::new();
        let mut missing = 0;
        for (_, chunks) in &batch {
            let mut is_whole = true;
            for chunk in chunks {
                is_whole &= match known.get(chunk) {
                    Some(&is_there) => is_there,
                    None => {
                        let is_there = self.store.has(chunk)?;
                        known.insert(*chunk, is_there);
                        is_there
                    }
                };
            }
            missing += usize::from(!is_whole);
        }
        if missing > 0 {
            return Err(Error::Gone(missing));
        }

        let mut journal = lock(&self.journal);
        if is_retired(&journal.database, device)? {
            return Err(Refusal::Denied.into());
        }
        let now = journal.now()?;
        // The same as it will be. A copy costs nothing, and if anything is refused, only this one is wrong.
        let mut tree = now.tree.clone();
        if is_known(now.database, id)? {
            if tree.get(id).is_none() {
                return Err(Refusal::Op(engine::Error::NotFound).into());
            }
            return Ok(Some(Undeleted {
                tree,
                id,
                files,
                made: 0,
            }));
        }
        let taken = |tree: &Tree, id| Error::Taken(path(tree, id, LONGEST_PATH).0);
        let is_folder = |tree: &Tree, id| {
            id == FileId::ROOT || tree.get(id).is_some_and(|it| it.kind == Kind::Folder)
        };
        let (mut all, mut all_origins) = (Batch::new(), Vec::new());
        let parent = if let Some(parent) = parent {
            if !is_folder(&tree, parent) {
                return Err(Refusal::Op(engine::Error::ParentNotFound).into());
            }
            parent
        } else {
            let Some((mut folder, gone)) = trash.place(&tree, index) else {
                return Ok(None);
            };
            for (index, back) in gone {
                let Removed { id, name, .. } = &trash.all[index];
                let there = Some(back).filter(|id| is_folder(&tree, *id));
                folder = match there.or_else(|| tree.at(folder, name)) {
                    Some(there) if is_folder(&tree, there) => there,
                    Some(there) => return Err(taken(&tree, there)),
                    None => {
                        let mut id = made_id(trash.deletion(index), *id);
                        if is_known(now.database, id)? {
                            id = FileId(u128::from_ne_bytes(random()?));
                        }
                        let op = Op::Create {
                            id,
                            parent: folder,
                            name: name.clone(),
                            kind: Kind::Folder,
                        };
                        tree.apply(&op).map_err(Refusal::Op)?;
                        let id = op.id();
                        all.push((op, Vec::new()));
                        all_origins.push(trash.all[index].version);
                        id
                    }
                };
            }
            folder
        };
        let made = all.len();
        let name = name.unwrap_or(&trash.all[index].name);
        if let Some(there) = tree.at(parent, name) {
            return Err(taken(&tree, there));
        }
        all.extend(batch);
        all_origins.extend(origins);
        if let Some((
            Op::Create {
                parent: old_parent,
                name: old_name,
                ..
            },
            _,
        )) = all.get_mut(made)
        {
            *old_parent = parent;
            *old_name = name.into();
        }
        for (op, _) in &all[made..] {
            tree.apply(op).map_err(Refusal::Op)?;
            refuse_foreign(op)?;
        }
        let request = Request {
            device,
            number: next_number(now.database, device)?,
            cursor: now.end(),
            batch: all,
        };
        // Without a look at the space that is left: this is little, and whoever has deleted something by
        // mistake cannot make any. But every folder in a deletion can be a deletion too, and come back as well,
        // so a visitor of the demo has a limit.
        journal.apply(&request, &sizes, Note::Undo(&all_origins))?;
        Ok(Some(Undeleted {
            tree,
            id,
            files,
            made,
        }))
    }
}
