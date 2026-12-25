use alloc::{borrow::Cow, vec};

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
/// a repository, and Git runs the commands that its `config` names.
pub(crate) fn without_foreign(remote: &Tree) -> Cow<'_, Tree> {
    let mut nodes = remote.iter().map(|(_, node)| node);
    if !nodes.any(|node| is_never_synced(node.parent, &node.name)) {
        return Cow::Borrowed(remote);
    }
    let mut tree = Tree::default();
    let mut folders = vec![FileId::ROOT];
    while let Some(folder) = folders.pop() {
        for (id, node) in remote.children(folder) {
            if !is_never_synced(folder, &node.name) {
                tree.create(id, folder, &node.name, node.kind)
                    .expect("it is the same in the other tree");
                folders.push(id);
            }
        }
    }
    Cow::Owned(tree)
}
