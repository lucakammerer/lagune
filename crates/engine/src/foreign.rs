use alloc::{collections::BTreeSet, vec::Vec};

use crate::{FileId, Tree, ignore::is_git_folder};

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
