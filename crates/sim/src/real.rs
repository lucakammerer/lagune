use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    path::{Path, PathBuf},
};

use client::Folder;
use engine::{FileId, Kind, Node, Op, Synced, Tree};

use crate::disk::Disk;

/// A real folder that has to have the same as a simulated disk all the time. The device scans and
/// changes both, and here they are compared.
pub struct Real {
    path: PathBuf,
    folder: Folder,
    /// Everything that the folder ever knew. If it asks for the id of one of these, it did not
    /// recognise it.
    known: BTreeSet<FileId>,
    scans: u32,
}

impl Real {
    /// Uses `path` for itself and starts with an empty folder.
    pub fn new(path: &Path) -> io::Result<Self> {
        match fs::remove_dir_all(path) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
            _ => {}
        }
        fs::create_dir_all(path.join("moving"))?;
        let synced = path.join("synced");
        fs::create_dir(&synced)?;
        Ok(Self {
            folder: Folder::open(&synced)?,
            path: synced,
            known: BTreeSet::new(),
            scans: 0,
        })
    }

    /// The user changes `old` to `new`. What was there before keeps its inode, and what is deleted
    /// gives its own back before anything new is created.
    pub fn change(&self, old: &Disk, new: &Disk) -> io::Result<()> {
        let place = |disk: &Disk| -> BTreeMap<FileId, PathBuf> {
            let entries = disk.iter();
            entries
                .map(|(path, entry)| (entry.id, self.path.join(path)))
                .collect()
        };
        let (from, to) = (place(old), place(new));
        let moving = |id: FileId| self.path.with_file_name("moving").join(id.0.to_string());
        let old: Vec<_> = old.iter().collect();
        for (_, entry) in old.iter().rev() {
            let path = &from[&entry.id];
            match to.get(&entry.id) {
                Some(new) if new == path => {}
                Some(_) => fs::rename(path, moving(entry.id))?,
                None if entry.bytes.is_some() => fs::remove_file(path)?,
                None => fs::remove_dir(path)?,
            }
        }
        let old: BTreeMap<_, _> = old.iter().map(|(_, entry)| (entry.id, entry)).collect();
        for (_, entry) in new.iter() {
            let path = &to[&entry.id];
            let before = from.get(&entry.id);
            if before.is_some_and(|before| before != path) {
                fs::rename(moving(entry.id), path)?;
            }
            match &entry.bytes {
                Some(bytes)
                    if old
                        .get(&entry.id)
                        .is_none_or(|old| old.bytes != entry.bytes) =>
                {
                    fs::write(path, bytes)?;
                }
                None if before.is_none() => fs::create_dir(path)?,
                _ => {}
            }
        }
        Ok(())
    }

    /// Scans the folder, which must find the same as the simulated device did on `disk`. Sometimes
    /// it reads everything.
    pub fn scan(
        &mut self,
        disk: &Disk,
        synced: &Synced,
        remote: &Tree,
        local: &Tree,
        ignored: &BTreeSet<FileId>,
    ) -> Result<(), String> {
        let mut unknown = Vec::new();
        let new_id = &mut |path: &str| {
            let id = disk.get(path).map_or(FileId::ROOT, |entry| entry.id);
            if id == FileId::ROOT || !self.known.insert(id) {
                unknown.push(path.to_string());
            }
            id
        };
        self.scans += 1;
        if self.scans.is_multiple_of(4) {
            self.folder.verify();
        }
        let result = self.folder.scan(synced, remote, new_id);
        result.map_err(|error| format!("the scan fails: {error}"))?;
        if !unknown.is_empty() {
            return Err(format!("the scan does not recognise {unknown:?}"));
        }
        if self.folder.ignored() != ignored || !self.folder.left_out().is_empty() {
            let found = (self.folder.ignored(), self.folder.left_out());
            return Err(format!("the scan ignores {found:?}, not {ignored:?}"));
        }
        self.compare(disk, local)
    }

    /// Does the same as the simulated device did on `disk`, or nothing if its user was faster.
    pub fn apply(
        &mut self,
        op: &Op,
        bytes: Option<&[u8]>,
        is_possible: bool,
        disk: &Disk,
        local: &Tree,
    ) -> Result<(), String> {
        let result = self.folder.apply(op, &mut bytes.unwrap_or_default());
        let is_done = result.map_err(|error| format!("{op:?} fails: {error}"))?;
        if is_done != is_possible {
            return Err(format!("{op:?}: done is {is_done}, possible {is_possible}"));
        }
        if !is_done {
            return self.compare_disk(disk);
        }
        if let Op::Create { id, .. } = op {
            self.known.insert(*id);
        }
        self.compare(disk, local)
    }

    /// `bytes` is what the file `id` has if it is still as it was at the last scan.
    pub fn read(&mut self, id: FileId, bytes: Option<&[u8]>) -> Result<(), String> {
        let mut read = || {
            let file = self.folder.read(id)?;
            file.map(io::read_to_string).transpose()
        };
        let found = read().map_err(|error| format!("cannot read {id:?}: {error}"))?;
        if found.as_deref().map(str::as_bytes) != bytes {
            return Err(format!("read {found:?} instead of {bytes:?}"));
        }
        Ok(())
    }

    pub fn change_id(&mut self, old: FileId, new: FileId) {
        if self.known.contains(&old) {
            self.folder.change_id(old, new);
            self.known.insert(new);
        }
    }

    fn compare(&self, disk: &Disk, local: &Tree) -> Result<(), String> {
        // Nobody reads the content of what is ignored.
        let without_content = |tree: &Tree| -> BTreeMap<FileId, (Node, bool)> {
            let nodes = tree.iter().map(|(id, node)| {
                let mut node = node.clone();
                let is_folder = node.kind == Kind::Folder;
                if self.folder.ignored().contains(&id) {
                    node.kind = Kind::Folder;
                }
                (id, (node, is_folder))
            });
            nodes.collect()
        };
        let (found, expected) = (self.folder.local(), local);
        if without_content(found) != without_content(expected) {
            return Err(format!("the folder has {found:?}, not {expected:?}"));
        }
        self.compare_disk(disk)
    }

    /// Looks for itself.
    fn compare_disk(&self, disk: &Disk) -> Result<(), String> {
        let mut found = BTreeMap::new();
        visit(&self.path, "", &mut found).map_err(|error| format!("cannot look: {error}"))?;
        let expected = disk.iter();
        let expected = expected.map(|(path, entry)| (path.to_string(), entry.bytes.clone()));
        let expected: BTreeMap<_, _> = expected.collect();
        if found != expected {
            return Err(format!("the folder has {found:?}, not {expected:?}"));
        }
        Ok(())
    }
}

/// Everything in `folder` by path. A folder has no bytes.
fn visit(
    folder: &Path,
    within: &str,
    found: &mut BTreeMap<String, Option<Vec<u8>>>,
) -> io::Result<()> {
    for entry in fs::read_dir(folder)? {
        let entry = entry?;
        let path = format!("{within}{}", entry.file_name().display());
        if path == ".cloud-unfinished" {
            continue;
        }
        if entry.file_type()?.is_dir() {
            visit(&entry.path(), &format!("{path}/"), found)?;
            found.insert(path, None);
        } else {
            found.insert(path, Some(fs::read(entry.path())?));
        }
    }
    Ok(())
}
