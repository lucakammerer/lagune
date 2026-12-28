use alloc::{
    collections::{BTreeMap, BTreeSet},
    vec::Vec,
};
use core::iter;

use crate::{
    FileId, Op, Tree,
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

/// The folders that Git takes for a repository although they are not called `.git`, or would if all
/// that is on the server came here. Git runs the commands that the `config` in there names, so nothing
/// that others do in one gets to the disk.
#[derive(Debug, Default)]
pub struct Repositories(BTreeSet<FileId>);

/// What makes a folder a repository: the first one, with either the second one, which says where the
/// others are, or both of the others.
const PARTS: [&str; 4] = ["HEAD", "commondir", "objects", "refs"];

impl Repositories {
    /// What only one of the two sides has counts too, because both come together in one folder.
    pub fn new(remote: &Tree, local: &Tree) -> Self {
        let mut found: BTreeMap<FileId, [bool; 4]> = BTreeMap::new();
        for (_, node) in remote.iter().chain(local.iter()) {
            if let Some(part) = PARTS.iter().position(|part| is_called(&node.name, part)) {
                found.entry(node.parent).or_default()[part] = true;
            }
        }
        let is_repository =
            |[head, common, objects, refs]: &[bool; 4]| *head && (*common || *objects && *refs);
        found.retain(|_, parts| is_repository(parts));
        Self(found.into_keys().collect())
    }

    /// The one in which `op` would change something in `local`, or which it would delete.
    pub fn changed_by(&self, op: &Op, remote: &Tree, local: &Tree) -> Option<FileId> {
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
            ways.find(|id| self.0.contains(id))
        })
    }
}
