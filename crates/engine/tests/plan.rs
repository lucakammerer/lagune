//! The time to plan must grow with the number of changes, not with its square. The limit is the
//! one for the release build, and a debug build has to keep it too.

use std::time::{Duration, Instant};

use engine::{Content, FileId, Kind, Op, Tree, plan};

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

/// Plans the way from every file named like its id to `name`, with exactly `operations`.
fn rename_all(name: impl Fn(u128) -> u128, operations: u128) {
    let (mut tree, target) = (files(|id| id), files(name));
    let start = Instant::now();
    let ops = plan(&tree, &target);
    let elapsed = start.elapsed();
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
