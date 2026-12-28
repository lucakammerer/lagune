use alloc::{
    collections::{BTreeMap, BTreeSet},
    vec::Vec,
};
use core::iter;

use crate::{
    FileId, Node, Op, Tree,
    ignore::{is_called, is_git_folder},
};

/// What has no place yet on a device, or was just taken out of it, is in this folder. It is in the
/// synced folder itself.
pub const UNFINISHED: &str = ".cloud-unfinished";

/// Whether no device ever sends something that is called `name` in the folder `parent`. So if it comes
/// from one, that is not our program. The server refuses it, and `merge` does not rely on that.
pub fn is_never_synced(parent: FileId, name: &str) -> bool {
    is_git_folder(name) || parent == FileId::ROOT && name == UNFINISHED
}

/// `remote` without what is never synced and what is in it. On a disk, a `.git` could take the place of
/// a repository, and Git runs the commands that its `config` names. `ids` is everything that is not
/// alike and synced on both sides, so all of this is in it. What is in it gets added.
pub(crate) fn without_foreign(remote: &Tree, ids: &mut BTreeSet<FileId>) -> Tree {
    let mut tree = remote.clone();
    let is_foreign = |id: &FileId| {
        let node = remote.get(*id);
        node.is_some_and(|node| is_never_synced(node.parent, &node.name))
    };
    let mut foreign: Vec<_> = ids.iter().copied().filter(is_foreign).collect();
    while let Some(id) = foreign.pop() {
        foreign.extend(remote.children(id).map(|(id, _)| id));
        ids.insert(id);
        tree.take(id);
    }
    tree
}

/// The folders that Git takes for a repository although they are not called `.git`. It runs the commands
/// that the `config` in there names, so others neither make a folder one nor change one.
#[derive(Debug, Default)]
pub struct Repositories {
    /// Those on the disk.
    here: BTreeSet<FileId>,
    /// Also those that would be one if all that is on the server came here.
    all: BTreeSet<FileId>,
}

/// What makes a folder a repository: the first one, with either the second one, which says where the
/// others are, or both of the others.
const PARTS: [&str; 4] = ["HEAD", "commondir", "objects", "refs"];

fn part(name: &str) -> Option<usize> {
    PARTS.iter().position(|part| is_called(name, part))
}

fn repositories<'a>(nodes: impl Iterator<Item = (FileId, &'a Node)>) -> BTreeSet<FileId> {
    let mut found: BTreeMap<FileId, [bool; 4]> = BTreeMap::new();
    for (_, node) in nodes {
        if let Some(part) = part(&node.name) {
            found.entry(node.parent).or_default()[part] = true;
        }
    }
    let is_repository =
        |[head, common, objects, refs]: &[bool; 4]| *head && (*common || *objects && *refs);
    found.retain(|_, parts| is_repository(parts));
    found.into_keys().collect()
}

impl Repositories {
    pub fn new(remote: &Tree, local: &Tree) -> Self {
        Self {
            here: repositories(local.iter()),
            all: repositories(remote.iter().chain(local.iter())),
        }
    }

    /// The one that `op` would change in `local`, or delete, or that a folder would become by it if the
    /// rest came too.
    pub fn changed_by(&self, op: &Op, remote: &Tree, local: &Tree) -> Option<FileId> {
        if let Op::Create { parent, name, .. } | Op::Move { parent, name, .. } = op
            && self.all.contains(parent)
            && part(name).is_some()
        {
            return Some(*parent);
        }
        let above = |id: FileId| Some(local.get(id).or(remote.get(id))?.parent);
        let from = match op {
            Op::Delete { id } => Some(*id),
            _ => above(op.id()),
        };
        let to = match op {
            Op::Create { parent, .. } | Op::Move { parent, .. } => Some(*parent),
            _ => None,
        };
        let mut folders = [from, to].into_iter().flatten();
        folders.find_map(|folder| {
            let mut ways = iter::successors(Some(folder), |id| above(*id));
            ways.find(|id| self.here.contains(id))
        })
    }
}
