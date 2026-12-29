use alloc::{
    collections::{BTreeMap, BTreeSet},
    vec::Vec,
};
use core::iter;

use crate::{
    FileId, Node, Op, Tree,
    ignore::{is_called, is_git_folder},
    plan::is_detour,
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
/// that the `config` in there names, so others neither make a folder one nor change one. One that is not
/// here yet does not get here at all.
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

    /// The one that `op` would change in `local`, bring there or delete, or that a folder would become by
    /// it if the rest came too. If it is within several, the outer one.
    pub fn changed_by(&self, op: &Op, remote: &Tree, local: &Tree) -> Option<FileId> {
        let above = |id: FileId| Some(local.get(id).or(remote.get(id))?.parent);
        let from = match op {
            Op::Create { id, .. } | Op::Delete { id } => Some(*id),
            _ => above(op.id()),
        };
        let to = match op {
            // It would not end if what comes after it is left out.
            Op::Move { id, name, .. } if is_detour(*id, name) => {
                remote.get(*id).map(|node| (node.parent, &node.name))
            }
            Op::Create { parent, name, .. } | Op::Move { parent, name, .. } => {
                Some((*parent, name))
            }
            _ => None,
        };
        let is_part =
            |parent: FileId, name: &str| self.all.contains(&parent) && part(name).is_some();
        let repository = |id: FileId| {
            let new = remote.get(id).filter(|_| local.get(id).is_none());
            if self.here.contains(&id) || new.is_some() && self.all.contains(&id) {
                return Some(id);
            }
            new.filter(|node| is_part(node.parent, &node.name))
                .map(|node| node.parent)
        };
        let folders = [from, to.map(|(parent, _)| parent)];
        let found = folders.into_iter().flatten().find_map(|folder| {
            let ways = iter::successors(Some(folder), |id| above(*id));
            ways.filter_map(repository).last()
        });
        let new_part = to.filter(|(parent, name)| is_part(*parent, name));
        found.or(new_part.map(|(parent, _)| parent))
    }

    /// Whether what others did with `id` never gets here because of one of these. Then only what is here
    /// counts, as nothing would end a wait for that.
    pub(crate) fn keep_out(&self, id: FileId, remote: &Tree, local: &Tree) -> bool {
        let op = match remote.get(id).cloned() {
            Some(Node { parent, name, .. }) => Op::Move { id, parent, name },
            None => Op::Delete { id },
        };
        self.changed_by(&op, remote, local).is_some()
    }
}
