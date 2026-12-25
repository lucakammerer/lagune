use alloc::{
    collections::{BTreeMap, BTreeSet},
    format,
    string::String,
    vec,
    vec::Vec,
};
use core::iter;

use crate::{FileId, Kind, Op, Tree};

/// The operations that turn one tree into another one, in an order in which every single one is
/// legal.
///
/// Whatever blocks an operation is changed first. Things that wait for each other in a circle
/// include one that waits for a name, for example if two files swapped theirs. The one that has
/// the name makes room with a detour: it gets a temporary name until its place is free. See
/// [`batch_len`] for how to hide that from others.
pub fn plan(from: &Tree, target: &Tree) -> Vec<Op> {
    let mut now = from.clone();
    let mut ops = Vec::new();
    let mut ids: Vec<FileId> = from.iter().chain(target.iter()).map(|(id, _)| id).collect();
    ids.sort_unstable();
    ids.dedup();
    // What is on a detour comes next, so that it is over soon.
    ids.reverse();
    while let Some(id) = ids.pop() {
        while next_step(&now, target, id).is_some() {
            // Each one waits for the next. A step may free the one before, so that one is tried
            // again after every step. This way the work grows with the steps only.
            let mut waiting = vec![id];
            let mut positions = BTreeMap::from([(id, 0)]);
            while let Some(op) = waiting
                .last()
                .and_then(|&last| next_step(&now, target, last))
            {
                let (op, position) = if now.apply(&op).is_ok() {
                    (op, waiting.len() - 1)
                } else {
                    let blocker = blocker(&now, target, &op).expect("something blocks it");
                    let Some(&start) = positions.get(&blocker) else {
                        positions.insert(blocker, waiting.len());
                        waiting.push(blocker);
                        continue;
                    };
                    let position = start + name_in_circle(&now, target, &waiting[start..]);
                    let op = make_room(&now, target, waiting[position]);
                    now.apply(&op).expect("a free name is always possible");
                    ids.push(waiting[position]);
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
fn blocker(now: &Tree, target: &Tree, op: &Op) -> Option<FileId> {
    let (id, parent, name) = match op {
        Op::Create {
            id, parent, name, ..
        }
        | Op::Move { id, parent, name } => (*id, *parent, name),
        Op::Edit { .. } => return None,
        Op::Delete { id } => return now.first_child(*id),
    };
    // The parent does not exist yet or is still a file, or the way up from it leads through `id`.
    // In the target tree it does not, so something on that way has to move.
    let is_different = |&above: &FileId| {
        let place = |tree: &Tree| tree.get(above).map(|node| (node.parent, node.kind));
        place(now) != place(target)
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
/// There always is one. Without names, something waits either for a folder above its target place
/// or, if it is to be deleted, for something in it. The first kind of waiting alone has no circle
/// because the target tree has none, and the second none because the current tree has none. They
/// do not mix either, because what is to be deleted is no folder in the target tree.
fn name_in_circle(now: &Tree, target: &Tree, circle: &[FileId]) -> usize {
    let has_name_for = |id, waiting| match (now.get(id), target.get(waiting)) {
        (Some(old), Some(new)) => (old.parent, &old.name) == (new.parent, &new.name),
        _ => false,
    };
    let before = circle.iter().cycle().skip(circle.len() - 1);
    iter::zip(circle, before)
        .position(|(&id, &waiting)| has_name_for(id, waiting))
        .expect("only names can be in a circle")
}

/// What has to happen to `id` next, or `None` if it is as it should be.
fn next_step(now: &Tree, target: &Tree, id: FileId) -> Option<Op> {
    let (old, new) = match (now.get(id), target.get(id)) {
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

/// Gives `id` a name in its folder that nothing has or wants.
fn make_room(now: &Tree, target: &Tree, id: FileId) -> Op {
    let parent = now.get(id).expect("it has the name").parent;
    let mut name = detour_name(id);
    while [now, target]
        .iter()
        .any(|tree| tree.at(parent, &name).is_some())
    {
        name.push('~');
    }
    Op::Move { id, parent, name }
}

fn detour_name(id: FileId) -> String {
    format!(".cloud-{:032x}", id.0)
}

/// Whether `name` is the temporary one of `id`. No user chose it, so it says nothing about the
/// name that `id` should have.
pub(crate) fn is_detour(id: FileId, name: &str) -> bool {
    name.starts_with(".cloud-") && name.trim_end_matches('~') == detour_name(id)
}

/// The file whose temporary name `name` is.
pub(crate) fn detour_id(name: &str) -> Option<FileId> {
    let id = name.strip_prefix(".cloud-")?.trim_end_matches('~');
    let id = FileId(u128::from_str_radix(id, 16).ok()?);
    is_detour(id, name).then_some(id)
}

/// How many of the first `ops` of a plan the server has to apply at once, with all or none of
/// them in its journal. More than one only for a detour, which ends with the last of them.
pub fn batch_len<'a>(ops: impl IntoIterator<Item = &'a Op>) -> usize {
    let mut on_detour = BTreeSet::new();
    let mut len = 0;
    for op in ops {
        len += 1;
        match op {
            Op::Move { id, name, .. } if is_detour(*id, name) => {
                on_detour.insert(*id);
            }
            Op::Move { id, .. } | Op::Delete { id } => {
                on_detour.remove(id);
            }
            Op::Create { .. } | Op::Edit { .. } => {}
        }
        if on_detour.is_empty() {
            break;
        }
    }
    len
}
