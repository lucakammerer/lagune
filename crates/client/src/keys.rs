//! Which file has which id.

use std::{
    collections::BTreeMap,
    hash::{DefaultHasher, Hash, Hasher},
    mem,
};

use engine::{FileId, Map};

use crate::folder::{has_older_date, lasting};

/// What the file system calls a file or folder for as long as it exists. Unlike the inode number,
/// nothing else ever gets it.
pub(crate) type Key = Box<[u8]>;

/// What changed about which file has which id. `None` if it is no longer so, and true if it only is as
/// soon as the file gets its place.
pub(crate) type Changes = BTreeMap<(FileId, Key), Option<bool>>;

#[derive(Default)]
pub(crate) struct Keys {
    /// The key of everything that was ever found or created here and is not known to be deleted. It
    /// may be in an ignored folder, where nobody looks.
    keys: Map<FileId, Key>,
    /// What is complete and about to get its place. If the process is killed, nobody knows whether it
    /// did, so until the next scan [`Keys::ids`] has it for both this key and the old one.
    prepared: BTreeMap<FileId, Key>,
    /// Every id with the hash of each of its keys. Others can have the same one.
    ids: Map<(u64, FileId), ()>,
    changes: Changes,
}

impl Keys {
    /// Everything that is stored already.
    pub fn new(keys: Map<FileId, Key>, prepared: BTreeMap<FileId, Key>) -> Self {
        // Sorted, so that no entry of the map has to make room for another one.
        let all = keys.iter().chain(&prepared);
        let mut sorted: Vec<_> = all.map(|(&id, key)| (hash(key), id)).collect();
        sorted.sort_unstable();
        let mut ids = Map::default();
        sorted.into_iter().for_each(|id| ids.insert(id, ()));
        Self {
            keys,
            prepared,
            ids,
            changes: Changes::new(),
        }
    }

    fn add(&mut self, id: FileId, key: Key, is_prepared: bool) {
        self.ids.insert((hash(&key), id), ());
        if is_prepared {
            self.prepared.insert(id, key);
        } else {
            self.keys.insert(id, key);
        }
    }

    pub fn get(&self, id: FileId) -> Option<&Key> {
        self.keys.get(&id)
    }

    pub fn prepared(&self) -> &BTreeMap<FileId, Key> {
        &self.prepared
    }

    /// More than one only for the names of a hard link, and for what is mounted twice.
    pub fn ids(&self, key: &Key) -> impl Iterator<Item = FileId> {
        let ids = self.with_hash_of(key);
        ids.filter(move |id| [self.keys.get(id), self.prepared.get(id)].contains(&Some(key)))
    }

    /// Those that could have this key by now, see [`has_older_date`].
    pub fn ids_with_later_date(&self, key: &Key) -> impl Iterator<Item = FileId> {
        let ids = self.with_hash_of(key);
        ids.filter(move |id| self.has_later_date(*id, key))
    }

    pub fn has_later_date(&self, id: FileId, key: &Key) -> bool {
        let old = self.keys.get(&id);
        old.is_some_and(|old| has_older_date(old, key))
    }

    fn with_hash_of(&self, key: &Key) -> impl Iterator<Item = FileId> {
        let hash = hash(key);
        let from_first = self.ids.iter_from(&(hash, FileId(0)));
        from_first.map_while(move |(&(other, id), ())| (other == hash).then_some(id))
    }

    /// Everything that has a key.
    pub fn iter(&self) -> impl Iterator<Item = FileId> {
        self.keys.iter().map(|(&id, _)| id)
    }

    /// What has to be stored since the last call, before anything else is told about these ids.
    pub fn take_changes(&mut self) -> Changes {
        mem::take(&mut self.changes)
    }

    pub fn know(&mut self, id: FileId, key: Key) {
        self.forget(id);
        self.changes.insert((id, key.clone()), Some(false));
        self.add(id, key, false);
    }

    pub fn forget(&mut self, id: FileId) -> Option<Key> {
        let key = self.keys.remove(&id)?;
        self.remove(id, &key);
        Some(key)
    }

    fn remove(&mut self, id: FileId, key: &Key) {
        self.ids.remove(&(hash(key), id));
        self.changes.insert((id, key.clone()), None);
    }

    pub fn prepare(&mut self, id: FileId, key: Key) {
        self.changes.insert((id, key.clone()), Some(true));
        self.add(id, key, true);
    }

    /// Notes that what was prepared for `id` has its place, or that it never got it.
    pub fn settle(&mut self, id: FileId, has_place: bool) {
        let Some(key) = self.prepared.remove(&id) else {
            return;
        };
        if has_place {
            self.know(id, key);
        } else {
            self.remove(id, &key);
        }
    }
}

fn hash(key: &Key) -> u64 {
    let mut hasher = DefaultHasher::new();
    lasting(key).hash(&mut hasher);
    hasher.finish()
}
