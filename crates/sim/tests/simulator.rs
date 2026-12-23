//! Tests of the simulator itself: it is only worth something if a broken engine cannot pass.

use std::{process::Command, thread};

use engine::{Op, Tree};
use sim::{Plan, check};

const SEEDS: std::ops::Range<u64> = 0..2000;

/// The first failure of an engine, which must name its seed and come back when replayed.
fn caught(plan: Plan) -> String {
    let (seed, failure) = SEEDS
        .into_iter()
        .find_map(|seed| Some((seed, check(seed, plan).err()?)))
        .expect("the simulator catches this engine");
    assert!(failure.contains(&format!("seed {seed}:")), "{failure}");
    assert_eq!(check(seed, plan), Err(failure.clone()), "not reproducible");
    failure
}

fn plan_without(synced: &Tree, local: &Tree, unwanted: fn(&Op) -> bool) -> Vec<Op> {
    let mut ops = engine::plan(synced, local);
    ops.retain(|op| !unwanted(op));
    ops
}

#[test]
fn the_engine_passes() {
    for seed in SEEDS {
        assert_eq!(check(seed, engine::plan), Ok(()));
    }
}

#[test]
fn catches_an_engine_that_forgets_edits() {
    let failure =
        caught(|synced, local| plan_without(synced, local, |op| matches!(op, Op::Edit { .. })));
    assert!(failure.contains("differ"), "{failure}");
}

#[test]
fn catches_an_engine_that_never_deletes() {
    caught(|synced, local| plan_without(synced, local, |op| matches!(op, Op::Delete { .. })));
}

#[test]
fn catches_a_move_done_as_delete_and_upload() {
    let failure = caught(|synced, local| {
        let ops = engine::plan(synced, local).into_iter();
        ops.flat_map(|op| match op {
            Op::Move { id, parent, name } => {
                let kind = local.get(id).or(synced.get(id)).expect("known").kind;
                let create = Op::Create {
                    id,
                    parent,
                    name,
                    kind,
                };
                vec![Op::Delete { id }, create]
            }
            other => vec![other],
        })
        .collect()
    });
    assert!(failure.contains("still has"), "{failure}");
}

/// Every operation is right, only the order is not.
#[test]
fn catches_an_engine_that_ignores_the_order() {
    let failure = caught(|synced, local| {
        let mut ops = engine::plan(synced, local);
        ops.reverse();
        ops
    });
    assert!(failure.contains("refused"), "{failure}");
}

/// Two files that swapped names need a detour through a third one.
#[test]
fn catches_an_engine_that_gives_up_on_swapped_names() {
    let failure = caught(|synced, local| {
        let is_final = |op: &Op| match op {
            Op::Move { id, parent, name } => local
                .get(*id)
                .is_some_and(|node| (node.parent, &node.name) == (*parent, name)),
            _ => true,
        };
        let ops = engine::plan(synced, local).into_iter();
        ops.take_while(is_final).collect()
    });
    assert!(failure.contains("differ"), "{failure}");
}

#[test]
fn catches_an_engine_that_never_finishes() {
    let failure = caught(|synced, local| {
        let mut ops = engine::plan(synced, local);
        if ops.is_empty() {
            ops.extend(local.iter().next().map(|(id, node)| Op::Move {
                id,
                parent: node.parent,
                name: node.name.clone(),
            }));
        }
        ops
    });
    assert!(failure.contains("no end"), "{failure}");
}

#[test]
fn names_the_seed_of_a_panic_and_of_a_hang() {
    assert!(caught(|_, _| panic!("on purpose")).contains("panicked"));
    let hang: Plan = |_, _| loop {
        thread::park();
    };
    assert_eq!(check(0, hang), Err("seed 0: hangs".into()));
}

fn run(args: &[&str]) -> (bool, String) {
    let output = Command::new(env!("CARGO_BIN_EXE_sim"))
        .args(args)
        .output()
        .expect("sim runs");
    let text = String::from_utf8_lossy(&output.stdout).into_owned();
    (output.status.success(), text)
}

#[test]
fn command_line() {
    assert_eq!(run(&["--seed", "7"]), (true, "1 histories passed\n".into()));
    let (success, text) = run(&["--seconds", "1"]);
    let histories = text.split(' ').next().and_then(|n| n.parse::<u64>().ok());
    assert!(success && histories > Some(1), "{text}");
    // A typo in a gate must not turn into a run that checks almost nothing.
    for wrong in [&["--second", "60"][..], &["--seconds"], &["--seed", "x"]] {
        assert_eq!(run(wrong), (false, String::new()), "{wrong:?}");
    }
}
