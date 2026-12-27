//! The time to plan must grow with the number of changes, not with its square, and hardly with the
//! number of files. The limit is the one for the release build, and a debug build has to keep it too.

use std::{collections::BTreeSet, time::Duration};

use engine::{Content, FileId, Held, Kind, Op, Synced, Tree, batch_len, merge, plan, with_ignored};
use rustix::time::{ClockId, clock_gettime};

const FILES: u128 = 10_000;

fn files(name: impl Fn(u128) -> u128) -> Tree {
    let mut tree = Tree::default();
    for id in 1..=FILES {
        let create = Op::Create {
            id: FileId(id),
            parent: FileId::ROOT,
            name: name(id).to_string(),
            kind: Kind::File(Content([0; 32])),
        };
        tree.apply(&create).unwrap();
    }
    tree
}

/// How long this thread has been running. Unlike a clock, it does not count what other programs do.
fn cpu_time() -> Duration {
    clock_gettime(ClockId::ThreadCPUTime).try_into().unwrap()
}

/// Plans the way from every file named like its id to `name`, with exactly `operations`.
fn rename_all(name: impl Fn(u128) -> u128, operations: u128) {
    let (mut tree, target) = (files(|id| id), files(name));
    let start = cpu_time();
    let ops = plan(&tree, &target);
    let elapsed = cpu_time() - start;
    for op in &ops {
        assert_eq!(tree.apply(op), Ok(()), "{op:?}");
    }
    assert!(tree == target, "the plan does not reach its target");
    assert_eq!(ops.len() as u128, operations);
    assert!(elapsed < Duration::from_secs(1), "took {elapsed:?}");
}

#[test]
fn every_file_takes_the_name_of_the_next_one() {
    rename_all(|id| id + 1, FILES);
}

#[test]
fn every_file_takes_the_name_of_the_previous_one() {
    rename_all(|id| id - 1, FILES);
}

/// One circle through all files, which needs one detour.
#[test]
fn every_file_takes_the_name_of_the_next_one_in_a_circle() {
    rename_all(|id| id % FILES + 1, FILES + 1);
}

/// Many small circles, which need a detour each.
#[test]
fn every_two_files_swap_names() {
    rename_all(|id| ((id - 1) ^ 1) + 1, FILES / 2 * 3);
}

/// Everything that a device does for one change if it knows many files already, compared with what it
/// does when all of them are new. Looking for what differs is all that may take longer with each file.
#[test]
fn one_change_does_not_cost_as_much_as_all_files() {
    let remote = files(|id| id);
    let mut synced = Synced::default();
    let start = cpu_time();
    let ops = plan(&Tree::default(), &remote);
    let for_all = cpu_time() - start;
    ops.iter().for_each(|op| synced.apply(op));

    let id = FileId(FILES / 2);
    let new = FileId(FILES + 1);
    let content = Content([1; 32]);
    let create = |parent, name: &str, kind| Op::Create {
        id: new,
        parent,
        name: name.into(),
        kind,
    };
    let (ignored, held) = (BTreeSet::new(), Held::default());
    for change in [
        Op::Edit { id, content },
        create(FileId::ROOT, "new", Kind::File(content)),
        Op::Move {
            id,
            parent: FileId::ROOT,
            name: "moved".into(),
        },
        Op::Delete { id },
    ] {
        for is_remote in [false, true] {
            let (mut remote, mut local) = (remote.clone(), files(|id| id));
            let side = if is_remote { &mut remote } else { &mut local };
            side.apply(&change).unwrap();
            let mut synced = synced.clone();

            let start = cpu_time();
            let before = synced.clone();
            let merged = merge(&mut synced, &remote, &local, &ignored, &held).unwrap();
            let on_disk = with_ignored(&synced, &merged, &local, &ignored);
            let ops = [plan(&local, &on_disk), plan(&remote, &merged)];
            let changed = synced.changes_since(&before);
            let elapsed = cpu_time() - start;

            let [ours, others] = [
                [vec![change.clone()], vec![]],
                [vec![], vec![change.clone()]],
            ];
            assert_eq!(ops, if is_remote { ours } else { others });
            assert!(changed.len() <= 1, "{changed:?}");
            assert!(
                elapsed < for_all / 4,
                "{change:?} took {elapsed:?}, and all files {for_all:?}"
            );
        }
    }
}

/// Three nested folders are turned inside out. The outermost one has to make room for the new one
/// with its name. Thousands of new files must not have to wait for that, so only the moves are one
/// batch.
#[test]
fn only_a_detour_is_applied_at_once() {
    let create = |id, parent, name: &str, kind| Op::Create {
        id: FileId(id),
        parent: FileId(parent),
        name: name.into(),
        kind,
    };
    let folder = |id, parent, name| create(id, parent, name, Kind::Folder);
    let file = Kind::File(Content([0; 32]));
    let tree = |ops: Vec<Op>| {
        let mut tree = Tree::default();
        ops.iter().for_each(|op| tree.apply(op).unwrap());
        tree
    };
    let [outer, middle, inner] = [FILES + 1, FILES + 2, FILES + 3];
    let from = tree(vec![
        folder(outer, 0, "top"),
        folder(middle, outer, "a"),
        folder(inner, middle, "b"),
        create(1, 0, "file", file),
    ]);
    // The first file waits for the folder in the middle, so it is planned with them.
    let mut target = vec![
        folder(inner, 0, "top"),
        folder(middle, inner, "b"),
        folder(outer, middle, "c"),
        create(1, outer, "a", file),
    ];
    target.extend((2..=FILES).map(|id| create(id, 0, &id.to_string(), file)));

    // The detour and one move for each of the four.
    let mut expected = vec![1; FILES as usize];
    expected[0] = 5;
    assert_eq!(batches(from, &tree(target)), expected);
}

/// The file `1` could not leave its place, so `3` cannot have it. `2` has nothing to do with that.
#[test]
fn what_is_left_out_holds_up_nothing_else() {
    let rename = |id, name: &str| Op::Move {
        id: FileId(id),
        parent: FileId::ROOT,
        name: name.into(),
    };
    let ops = [rename(2, "free"), rename(3, "1")];
    assert_eq!(batch_len(&files(|id| id), &ops), 1);
}

/// How many operations the server has to apply at once, one batch after the other.
fn batches(mut tree: Tree, target: &Tree) -> Vec<usize> {
    let start = cpu_time();
    let ops = plan(&tree, target);
    let elapsed = cpu_time() - start;
    assert!(elapsed < Duration::from_secs(1), "took {elapsed:?}");
    let mut rest = &ops[..];
    let mut batches = Vec::new();
    while !rest.is_empty() {
        let (batch, after) = rest.split_at(batch_len(&tree, rest));
        for op in batch {
            assert_eq!(tree.apply(op), Ok(()), "{op:?}");
        }
        batches.push(batch.len());
        rest = after;
    }
    assert!(tree == *target, "the plan does not reach its target");
    batches
}

/// A program saves many files as new ones, and every second time it keeps the old one with another
/// name. The server gets each together with the old one, but does not have to apply all of them at
/// once.
#[test]
fn what_replaces_a_file_is_applied_with_what_leaves() {
    let from = files(|id| id);
    let mut target = from.clone();
    for old in 1..=FILES / 2 {
        let id = FileId(old);
        let leave = if old % 2 == 0 {
            let (parent, name) = (FileId::ROOT, format!("{old}~"));
            Op::Move { id, parent, name }
        } else {
            Op::Delete { id }
        };
        // Ids are random, so the new ones have another order.
        let create = Op::Create {
            id: FileId(FILES + 1 + old * 7 % FILES),
            parent: FileId::ROOT,
            name: old.to_string(),
            kind: Kind::File(Content([1; 32])),
        };
        for op in [leave, create] {
            target.apply(&op).unwrap();
        }
    }
    assert_eq!(batches(from, &target), vec![2; FILES as usize / 2]);
}
