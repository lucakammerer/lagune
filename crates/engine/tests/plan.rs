//! The time to plan must grow with the number of changes, not with its square. The limit is the
//! one for the release build, and a debug build has to keep it too.

use std::time::Duration;

use engine::{Content, FileId, Kind, Op, Tree, batch_len, plan};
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

    let ops = plan(&from, &tree(target));
    let mut rest = &ops[..];
    let mut batches = Vec::new();
    while !rest.is_empty() {
        let (batch, after) = rest.split_at(batch_len(rest));
        batches.push(batch.len());
        rest = after;
    }
    // The detour and one move for each of the four.
    let mut expected = vec![1; FILES as usize];
    expected[0] = 5;
    assert_eq!(batches, expected);
}
