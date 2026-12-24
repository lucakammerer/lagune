use alloc::{collections::BTreeMap, format, vec, vec::Vec};
use core::iter;

use crate::{FileId, Kind, Op, Tree};

/// The operations that turn the last synced tree into the local one, in an order in which every
/// single one is legal.
///
/// Whatever blocks an operation is changed first. Things that wait for each other in a circle
/// include one that waits for a name, for example if two files swapped theirs. The one that has
/// the name makes room by moving to the root under a temporary name.
pub fn plan(synced: &Tree, local: &Tree) -> Vec<Op> {
    let mut now = synced.clone();
    let mut ops = Vec::new();
    let mut ids: Vec<FileId> = synced
        .iter()
        .chain(local.iter())
        .map(|(id, _)| id)
        .collect();
    ids.sort_unstable();
    ids.dedup();
    for id in ids {
        while next_step(&now, local, id).is_some() {
            // Each one waits for the next. A step may free the one before, so that one is tried
            // again after every step. This way the work grows with the steps only.
            let mut waiting = vec![id];
            let mut positions = BTreeMap::from([(id, 0)]);
            while let Some(op) = waiting
                .last()
                .and_then(|&last| next_step(&now, local, last))
            {
                let (op, position) = if now.apply(&op).is_ok() {
                    (op, waiting.len() - 1)
                } else {
                    let blocker = blocker(&now, local, &op).expect("something blocks it");
                    let Some(&start) = positions.get(&blocker) else {
                        positions.insert(blocker, waiting.len());
                        waiting.push(blocker);
                        continue;
                    };
                    let position = start + name_in_circle(&now, local, &waiting[start..]);
                    let op = make_room(&now, local, waiting[position]);
                    now.apply(&op)
                        .expect("a free name in the root is always possible");
                    (op, position)
                };
                ops.push(op);
                for changed in waiting.drain(position..) {
                    positions.remove(&changed);
                }
            }
        }
    }
    ops
}

/// What has to change before the refused `op` is possible.
fn blocker(now: &Tree, local: &Tree, op: &Op) -> Option<FileId> {
    let (id, parent, name) = match op {
        Op::Create {
            id, parent, name, ..
        }
        | Op::Move { id, parent, name } => (*id, *parent, name),
        Op::Edit { .. } => return None,
        Op::Delete { id } => return now.first_child(*id),
    };
    // The parent does not exist yet or is still a file, or the way up from it leads through `id`.
    // In the local tree it does not, so something on that way has to move.
    let is_different = |&above: &FileId| {
        let place = |tree: &Tree| tree.get(above).map(|node| (node.parent, node.kind));
        place(now) != place(local)
    };
    now.at(parent, name)
        .filter(|&other| other != id)
        .or_else(|| {
            iter::successors(Some(parent), |&above| Some(now.get(above)?.parent)).find(is_different)
        })
}

/// The position of one that has the name the one before it waits for. The first comes after the
/// last.
///
/// There always is one. Without names, something waits either for a folder above its local place
/// or, if it is to be deleted, for something in it. The first kind of waiting alone has no circle
/// because the local tree has none, and the second none because the current tree has none. They
/// do not mix either, because what is to be deleted is no folder in the local tree.
fn name_in_circle(now: &Tree, local: &Tree, circle: &[FileId]) -> usize {
    let has_name_for = |id, waiting| match (now.get(id), local.get(waiting)) {
        (Some(old), Some(new)) => (old.parent, &old.name) == (new.parent, &new.name),
        _ => false,
    };
    let before = circle.iter().cycle().skip(circle.len() - 1);
    iter::zip(circle, before)
        .position(|(&id, &waiting)| has_name_for(id, waiting))
        .expect("only names can be in a circle")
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
