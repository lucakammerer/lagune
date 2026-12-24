use alloc::{collections::BTreeMap, vec, vec::Vec};

use crate::{FileId, Kind, Node, Op, Tree};

/// What this device and the server last agreed on, for every file and folder on its own.
///
/// While both sides are only partly synced, this does not have to be a [`Tree`]: if each side
/// moved another folder, both old and new places can be in here, even as a circle.
#[derive(Clone, Debug, Default)]
pub struct Synced(BTreeMap<FileId, Node>);

impl Synced {
    /// Records an operation that one side took over from the other.
    pub fn apply(&mut self, op: &Op) {
        match op.clone() {
            Op::Create {
                id,
                parent,
                name,
                kind,
            } => {
                self.0.insert(id, Node { parent, name, kind });
            }
            Op::Edit { id, content } => {
                if let Some(node) = self.0.get_mut(&id) {
                    node.kind = Kind::File(content);
                }
            }
            Op::Move { id, parent, name } => {
                if let Some(node) = self.0.get_mut(&id) {
                    (node.parent, node.name) = (parent, name);
                }
            }
            Op::Delete { id } => {
                self.0.remove(&id);
            }
        }
    }

    /// Records what both sides have alike, however it got there.
    fn agree(&mut self, id: FileId, remote: Option<&Node>, local: Option<&Node>) {
        match (remote, local) {
            (None, None) => {
                self.0.remove(&id);
            }
            (Some(remote), Some(local)) => {
                let node = self.0.entry(id).or_insert_with(|| remote.clone());
                if (remote.parent, &remote.name) == (local.parent, &local.name) {
                    (node.parent, node.name) = (remote.parent, remote.name.clone());
                }
                if remote.kind == local.kind {
                    node.kind = remote.kind;
                }
            }
            _ => {}
        }
    }
}

/// The tree with the changes of both sides, which both should become. `None` if the changes
/// contradict each other; then nothing may be synced, because one of them would be lost.
pub fn merge(synced: &mut Synced, remote: &Tree, local: &Tree) -> Option<Tree> {
    let mut ids: Vec<FileId> = synced.0.keys().copied().collect();
    ids.extend(remote.iter().chain(local.iter()).map(|(id, _)| id));
    ids.sort_unstable();
    ids.dedup();
    let mut children: BTreeMap<FileId, Vec<(FileId, Node)>> = BTreeMap::new();
    for id in ids {
        let (remote, local) = (remote.get(id), local.get(id));
        if let Some(node) = merge_node(synced.0.get(&id), remote, local)? {
            children.entry(node.parent).or_default().push((id, node));
        }
        synced.agree(id, remote, local);
    }
    // From the root down. What is left over has no parent or is in a circle.
    let mut merged = Tree::default();
    let mut parents = vec![FileId::ROOT];
    while let Some(parent) = parents.pop() {
        for (id, Node { parent, name, kind }) in children.remove(&parent).unwrap_or_default() {
            let create = Op::Create {
                id,
                parent,
                name,
                kind,
            };
            merged.apply(&create).ok()?;
            parents.push(id);
        }
    }
    children.is_empty().then_some(merged)
}

/// The outer `None` is a conflict, the inner one means that there is no such node.
fn merge_node(
    synced: Option<&Node>,
    remote: Option<&Node>,
    local: Option<&Node>,
) -> Option<Option<Node>> {
    if let Some(node) = changed(synced, remote, local) {
        return Some(node.cloned());
    }
    // Both sides changed it, which is fine if one moved and the other one edited it.
    let (synced, remote, local) = (synced?, remote?, local?);
    let place = |node: &Node| (node.parent, node.name.clone());
    let (parent, name) = changed(place(synced), place(remote), place(local))?;
    let kind = changed(synced.kind, remote.kind, local.kind)?;
    Some(Some(Node { parent, name, kind }))
}

/// The value of the side that changed it. `None` if both did, and not to the same.
fn changed<T: PartialEq>(synced: T, remote: T, local: T) -> Option<T> {
    if local == synced || local == remote {
        Some(remote)
    } else {
        (remote == synced).then_some(local)
    }
}
