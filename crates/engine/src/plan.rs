use alloc::{format, vec::Vec};

use crate::{FileId, Kind, Op, Tree};

/// The operations that turn the last synced tree into the local one, in an order in which every
/// single one is legal.
///
/// Whatever is possible is done first, until nothing is left. Only names can then be in a circle,
/// for example two files that swapped theirs. One of them makes room by moving to the root under
/// a temporary name.
pub fn plan(synced: &Tree, local: &Tree) -> Vec<Op> {
    let mut now = synced.clone();
    let mut ops = Vec::new();
    let mut open: Vec<FileId> = synced
        .iter()
        .chain(local.iter())
        .map(|(id, _)| id)
        .collect();
    open.sort_unstable();
    open.dedup();
    loop {
        let before = ops.len();
        open.retain(|&id| {
            while let Some(op) = next_step(&now, local, id) {
                if now.apply(&op).is_err() {
                    return true;
                }
                ops.push(op);
            }
            false
        });
        if open.is_empty() {
            return ops;
        }
        if ops.len() == before {
            let blocker = open.iter().find_map(|&id| {
                let wanted = local.get(id)?;
                now.at(wanted.parent, &wanted.name)
                    .filter(|&other| other != id)
            });
            let Some(op) = blocker.map(|id| make_room(&now, local, id)) else {
                unreachable!("only taken names can block every operation");
            };
            now.apply(&op)
                .expect("a free name in the root is always possible");
            ops.push(op);
        }
    }
}

/// What has to happen to `id` next, or `None` if it is as it should be.
fn next_step(now: &Tree, local: &Tree, id: FileId) -> Option<Op> {
    let (old, new) = match (now.get(id), local.get(id)) {
        (None, None) => return None,
        (Some(_), None) => return Some(Op::Delete { id }),
        (None, Some(new)) => {
            return Some(Op::Create {
                id,
                parent: new.parent,
                name: new.name.clone(),
                kind: new.kind,
            });
        }
        (Some(old), Some(new)) => (old, new),
    };
    match (old.kind, new.kind) {
        (Kind::Folder, Kind::Folder) => {}
        (Kind::File(old), Kind::File(content)) if old == content => {}
        (Kind::File(_), Kind::File(content)) => return Some(Op::Edit { id, content }),
        // A file cannot become a folder, so it is replaced by one.
        _ => return Some(Op::Delete { id }),
    }
    let is_moved = (old.parent, &old.name) != (new.parent, &new.name);
    is_moved.then(|| Op::Move {
        id,
        parent: new.parent,
        name: new.name.clone(),
    })
}

/// Moves `id` out of the way, to a name that nothing has or wants.
fn make_room(now: &Tree, local: &Tree, id: FileId) -> Op {
    let mut name = format!(".cloud-{:032x}", id.0);
    while [now, local]
        .iter()
        .any(|tree| tree.at(FileId::ROOT, &name).is_some())
    {
        name.push('~');
    }
    Op::Move {
        id,
        parent: FileId::ROOT,
        name,
    }
}
