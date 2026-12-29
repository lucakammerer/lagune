//! Tests of the simulator itself: it is only worth something if a broken engine cannot pass.

use std::{path::Path, process::Command, thread};

use engine::{Aside, FileId, IgnoreFiles, Kind, Node, Op, Rules, Tree};
use sim::{Engine, Merge, Plan, check, check_on_disk};

const SEEDS: std::ops::Range<u64> = 0..2000;

fn caught(plan: Plan) -> String {
    caught_engine(Engine {
        plan,
        ..Engine::default()
    })
}

fn caught_merge(merge: Merge) -> String {
    caught_engine(Engine {
        merge,
        ..Engine::default()
    })
}

/// The first failure of an engine, which must name its seed and come back when replayed.
fn caught_engine(engine: Engine) -> String {
    let (seed, failure) = SEEDS
        .into_iter()
        .find_map(|seed| Some((seed, check(seed, engine).err()?)))
        .expect("the simulator catches this engine");
    assert!(failure.contains(&format!("seed {seed}:")), "{failure}");
    assert_eq!(
        check(seed, engine),
        Err(failure.clone()),
        "not reproducible"
    );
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
        assert_eq!(check(seed, Engine::default()), Ok(()));
    }
}

/// More devices, long times without a connection, names like those of conflict copies and so on. These
/// seeds are large because the smaller ones keep the histories they always had.
#[test]
fn wide_histories_pass() {
    let first = 1u64 << 32;
    for seed in (first..first + 2000).filter(|seed| seed / 2 % 4 == 2) {
        assert_eq!(check(seed, Engine::default()), Ok(()));
    }
}

/// Smaller seeds do not know `.laguneignore`, because they keep the histories they always had.
#[test]
fn histories_with_all_files_with_rules_pass() {
    let first = 1u64 << 32;
    for seed in (first..first + 2000).filter(|seed| seed / 2 % 8 == 7) {
        assert_eq!(check(seed, Engine::default()), Ok(()));
    }
}

/// Users who are faster than the device and do what it has just planned. Smaller seeds do not have them.
#[test]
fn histories_with_hasty_users_pass() {
    let first = 1u64 << 32;
    for seed in (first..first + 8000).filter(|seed| seed / 2 % 8 == 3) {
        assert_eq!(check(seed, Engine::default()), Ok(()));
    }
}

/// These seeds were found before new files waited for rules, and only without that they still have the
/// rare histories that they are here for. The real engine has to pass with them too.
fn check_also_hasty(seed: u64) -> Result<(), String> {
    let hasty = Engine {
        waits_for_rules: |_, _, _, _, _| false,
        ..Engine::default()
    };
    check(seed, hasty)?;
    check(seed, Engine::default())
}

/// Two files with rules went away one after the other, and only one came back, or something new in the
/// place of only one. Too rare for `SEEDS`.
#[test]
fn rules_that_go_away_one_by_one_are_all_missed() {
    for seed in [
        200031194, 200033659, 200072151, 200086603, 200133302, 5009346,
    ] {
        assert_eq!(check_also_hasty(seed), Ok(()));
    }
}

/// The same file with rules went away from two places, and only one of them has it back.
#[test]
fn rules_that_went_away_from_two_places_are_both_missed() {
    for seed in [700074322, 700380803] {
        assert_eq!(check_also_hasty(seed), Ok(()));
    }
}

/// Something that had to stay ignored was sent. The gate found this one by chance.
#[test]
fn what_stays_ignored_is_not_sent_in_rare_histories() {
    assert_eq!(check(13376203788795816594, Engine::default()), Ok(()));
}

/// Something new stays ignored. The gate found this one by chance, and it was a mistake of the simulator.
#[test]
fn what_is_new_may_stay_ignored_in_rare_histories() {
    assert_eq!(check(10832737709357988170, Engine::default()), Ok(()));
}

/// A computer goes back to a snapshot and brings back what a user has deleted since. Or it goes back twice,
/// and what got a new id in between was never sent. The simulator took both for a mistake once.
#[test]
fn what_a_computer_brings_back_from_a_snapshot_passes() {
    for seed in [30625, 55637, 80441, 422756, 479696, 1245, 4624, 6445, 26984] {
        assert_eq!(check(seed, Engine::default()), Ok(()));
    }
}

/// Two users edit the same file, which got its id from a device. The simulator took the conflict copy for one
/// of another file, because the ids that a device gives followed each other.
#[test]
fn a_copy_belongs_to_the_file_that_was_edited() {
    assert_eq!(check(324477, Engine::default()), Ok(()));
}

/// Two users edit the second one of two copies of the same version. The simulator took the conflict copy for
/// one of the first, because its id is almost the same.
#[test]
fn a_copy_belongs_to_the_copy_that_was_edited() {
    assert_eq!(check(4415701858331609705, Engine::default()), Ok(()));
}

/// A user deletes a conflict copy, and later the same version is in conflict again. The simulator took the new
/// copy for the old one, because it has the same id.
#[test]
fn a_deleted_copy_may_be_made_again() {
    assert_eq!(check(4797799956056016941, Engine::default()), Ok(()));
}

/// These were rare enough for many hours. Two lost a file after a restore of the server, three kept the name of
/// a detour, one undid two folder moves instead of one, some left out something new or sent what is ignored, and
/// in the others the simulator was wrong. The tests that say how are in `restored.rs`, `ignored.rs` and
/// `lib.rs`, and in `tree.rs` of the engine.
#[test]
fn histories_that_only_long_runs_found_pass() {
    for seed in [
        36000534150,
        17350226354865291933,
        37000444569,
        38000282596,
        39000414304,
        40000150562,
        34000056822,
        33000310554,
        45000802358,
        47000025271,
        44000140934,
        46000817872,
        42000694992,
        58000189450,
        62000209592,
        63000135046,
        72000000091,
        73000134574,
        70000113671,
        82000250090,
        75000008990,
        83000144086,
        72000216019,
        71000174803,
        91000111755,
        93000000423,
        96000381191,
        302000071025,
        305000135848,
        306000033261,
        314000093623,
        403000219113,
        454000365102,
        461000330123,
        465000046185,
        572000372646,
        574000223191,
        606000073843,
        622000105231,
        901000028912,
        909000157601,
        813000189762,
        1031000160462,
        1210000423059,
    ] {
        assert_eq!(check(seed, Engine::default()), Ok(()));
    }
}

/// This engine deletes what got a new id after a computer went back, as soon as the server has it. The same
/// bytes are often still in another file, so only its user would notice. The simulator does before anything is
/// sent. For what gets lost without a deletion, see `catches_the_loss_of_what_got_a_new_id` in `lib.rs`.
#[test]
fn catches_an_engine_that_loses_what_got_a_new_id_after_a_computer_went_back() {
    let engine = Engine {
        merge: |synced, remote, local, ignored, held| {
            let mut merged = engine::merge(synced, remote, local, ignored, held)?;
            // A device counts them, and all others are random.
            let is_new = |id: &FileId| id.0 < 1 << 80 && remote.get(*id).is_some();
            let ids: Vec<_> = local.iter().map(|(id, _)| id).filter(is_new).collect();
            for id in ids {
                let _ = merged.apply(&Op::Delete { id });
            }
            Ok(merged)
        },
        ..Engine::default()
    };
    let seeds = (0..100_000u64).filter(|seed| seed / 4 % 13 == 12 && seed / 2 % 2 == 0);
    let mut failures = seeds.filter_map(|seed| check(seed, engine).err());
    let is_noticed = |failure: String| failure.contains("but the user still has");
    assert!(failures.any(is_noticed));
}

/// Something ignored takes the place of a deleted folder, or one where nothing was ever synced. Or
/// the simulator itself lost track of what is ignored and of what the users want. Too rare for
/// `SEEDS`.
#[test]
fn rare_histories_with_ignored_files_pass() {
    for seed in [
        200134126,
        300008526,
        300251346,
        300266463,
        300282731,
        300376839,
        300464362,
        300574358,
        300702959,
        300839487,
        300883694,
        300946703,
        300949935,
        301686442,
        700059910,
        700104582,
        20006342,
        60054691,
        17901146643082470811,
        5569343,
        5712871,
        14165850325344825170,
        4797799956056020802,
        2203825021751,
    ] {
        assert_eq!(check_also_hasty(seed), Ok(()));
    }
}

/// A user moves a file into a folder and deletes it there, but the device sends the move first. On another
/// device something ignored has that place, and makes room for a file that no user wants any more.
#[test]
fn what_is_ignored_may_make_room_for_what_is_about_to_be_deleted() {
    assert_eq!(check(4565332281093940914, Engine::default()), Ok(()));
}

/// A user deletes a folder in two steps, first what is in it. Another user has put a file in there, which
/// brings it back, and then deletes that file, but not the folder. The simulator wanted it to be gone. In the
/// second history, the server knew of the deletion first.
#[test]
fn a_folder_may_stay_when_the_file_that_brought_it_back_is_gone() {
    for seed in [14713725217634718765, 10679491064075186240] {
        assert_eq!(check(seed, Engine::default()), Ok(()));
    }
}

/// A user moves a file out of a folder and deletes both, one after the other. Another user has given the folder
/// a new name, so it stays with everything in it, and then gives it the old name again. The simulator only
/// looked for a new name after the pause.
#[test]
fn what_was_in_a_moved_folder_may_stay_when_the_folder_is_moved_back() {
    for seed in [15149904787467700777, 1603553156647046993] {
        assert_eq!(check(seed, Engine::default()), Ok(()));
    }
}

/// Others delete a folder, and it stays on one device because of what is ignored in it. Its user moves the
/// folder around it, which was deleted too, so both come back. The simulator took the first one for ignored,
/// because a rule matches it.
#[test]
fn a_folder_that_a_rule_matches_may_come_back_with_the_one_around_it() {
    assert_eq!(check(615000084315, Engine::default()), Ok(()));
}

/// Others have moved a file with rules back while it is on a detour on this device, where the rules of its user
/// have to make room for it. The simulator took it for one that is there, so nothing could stay ignored.
#[test]
fn what_is_ignored_may_stay_so_while_rules_are_on_a_detour() {
    assert_eq!(check(917000227475, Engine::default()), Ok(()));
}

/// Those in which the server is restored from backups.
fn seeds_with_restores(count: u64) -> impl Iterator<Item = u64> {
    (0..count).map(|number| number / 4 * 44 + 40 + number % 4)
}

/// `SEEDS` has only a few of these. The others were found by a wide run of a simulator that restored its
/// server in another way.
#[test]
fn histories_with_restores_pass() {
    let rare = [
        300782, 490555, 556906, 583878, 5569343, 5712871, 7043531, 7048039,
    ];
    for seed in seeds_with_restores(1000).chain(rare) {
        assert_eq!(check(seed, Engine::default()), Ok(()));
    }
}

/// What the server has forgotten looks deleted there, or like an old version that is new.
#[test]
fn catches_an_engine_that_does_not_notice_a_restore() {
    let engine = Engine {
        rewind: |_, _, _, _, _, _| {},
        ..Engine::default()
    };
    let mut failures = seeds_with_restores(4000).filter_map(|seed| check(seed, engine).err());
    assert!(failures.any(|failure| failure.contains("lost")));
}

/// It takes what is only on its way for a deletion by the user, and sends what is ignored.
#[test]
fn catches_an_engine_that_takes_a_backup_for_what_it_had() {
    let engine = Engine {
        rewind: |synced, _, _, _, _, journal| {
            *synced = Default::default();
            journal.iter().for_each(|op| synced.apply(op));
        },
        ..Engine::default()
    };
    let mut failures = seeds_with_restores(4000).filter_map(|seed| check(seed, engine).err());
    assert!(failures.any(|failure| failure.contains("which is ignored")));
}

/// A user has an empty folder that is ignored, and gets a new one with the same name, so both become one.
/// But another user has deleted the new one since. The simulator wanted it back because of the ignored one.
#[test]
fn what_became_one_with_a_deleted_folder_goes_with_it() {
    assert_eq!(check(7043531, Engine::default()), Ok(()));
}

/// A user deletes a file after a restore, and only then another device notices that and sends the file again.
/// The deletion arrives there, but the server is restored once more. The simulator called that a loss.
#[test]
fn what_a_user_deleted_before_others_noticed_a_restore_may_be_gone() {
    assert_eq!(check(905651, Engine::default()), Ok(()));
}

/// Two users have moved the same file to where it is ignored, so one of the two got a new id during a pause.
/// The device made its next plan without a scan after that, and the simulator forgot that the file may stay
/// ignored.
#[test]
fn what_is_ignored_may_stay_so_with_a_new_id() {
    assert_eq!(check(1247486, Engine::default()), Ok(()));
}

/// Something is synced only since the rules changed on another device. The next one gets it and is
/// killed before it records that. If its user moves it to where it is ignored, it comes back. If they
/// move it elsewhere, that is a conflict.
#[test]
fn a_killed_device_does_not_know_that_its_user_has_seen_something() {
    for seed in [440235126895330387, 16135423924639511347] {
        assert_eq!(check_also_hasty(seed), Ok(()));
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

/// What another device added looks deleted, because it is not on this one yet. So the devices
/// undo each other's changes forever.
#[test]
fn catches_an_engine_that_ignores_other_devices() {
    let failure = caught_merge(|_, _, local, _, _| Ok(local.clone()));
    assert!(failure.contains("no end"), "{failure}");
}

#[test]
fn catches_an_engine_that_overwrites_what_was_not_sent() {
    let failure = caught_merge(|_, remote, _, _, _| Ok(remote.clone()));
    assert!(failure.contains("lost"), "{failure}");
}

/// Without the last synced tree, a deleted file looks like one that is new on the other side. All
/// devices agree in the end, only not on what their users did.
#[test]
fn catches_an_engine_that_brings_deleted_files_back() {
    let failure = caught_merge(|_, remote, local, _, _| {
        let mut merged = local.clone();
        for (id, node) in remote.iter() {
            let _ = merged.apply(&Op::Create {
                id,
                parent: node.parent,
                name: node.name.clone(),
                kind: node.kind,
            });
        }
        Ok(merged)
    });
    assert!(failure.contains("differ"), "{failure}");
}

/// One user moves a file and another one edits it. Taking the whole file from one side loses the
/// change of the other.
#[test]
fn catches_an_engine_that_does_not_combine_move_and_edit() {
    let failure = caught_merge(|synced, remote, local, ignored, held| {
        let mut merged = engine::merge(synced, remote, local, ignored, held)?;
        for (id, new) in local.iter() {
            if let Some(old) = remote.get(id)
                && (old.parent, &old.name) != (new.parent, &new.name)
                && let Kind::File(content) = new.kind
            {
                let _ = merged.apply(&Op::Edit { id, content });
            }
        }
        Ok(merged)
    });
    assert!(failure.contains("nobody replaced"), "{failure}");
}

/// It stops at every conflict, and at changes on both sides that are none.
#[test]
fn catches_an_engine_that_gives_up_if_both_sides_changed() {
    let failure = caught_merge(|synced, remote, local, ignored, held| {
        let merged = engine::merge(synced, remote, local, ignored, held)?;
        if merged == *remote || merged == *local {
            Ok(merged)
        } else {
            Err(Vec::new())
        }
    });
    assert!(failure.contains("differ"), "{failure}");
}

/// The last one wins, and the other version is gone without a copy.
#[test]
fn catches_an_engine_that_makes_no_conflict_copies() {
    let failure = caught_merge(|synced, remote, local, ignored, held| {
        let mut local = local.clone();
        engine::merge(synced, remote, &local, ignored, held).or_else(|asides| {
            for Aside { id, op } in asides {
                if let (Op::Create { .. }, Some(node)) = (op, remote.get(id))
                    && let Kind::File(content) = node.kind
                {
                    local.apply(&Op::Edit { id, content }).unwrap();
                }
            }
            engine::merge(synced, remote, &local, ignored, held)
        })
    });
    assert!(failure.contains("nobody replaced"), "{failure}");
}

/// The edited version is still in the history of the server, but no user would look for it there.
#[test]
fn catches_an_engine_that_deletes_what_another_user_edited() {
    let failure = caught_merge(|synced, remote, local, ignored, held| {
        let deleted_here =
            |(id, _): &(FileId, &Node)| local.get(*id).is_none() && synced.get(*id).is_some();
        let deleted: Vec<_> = remote
            .iter()
            .filter(deleted_here)
            .map(|(id, _)| id)
            .collect();
        let mut merged = engine::merge(synced, remote, local, ignored, held)?;
        for id in deleted {
            let _ = merged.apply(&Op::Delete { id });
        }
        Ok(merged)
    });
    assert!(failure.contains("nobody replaced"), "{failure}");
}

/// When the conflict copy of another device arrives, it takes back what its own user moved. All devices
/// agree on that and every version is there, so only what nobody disputes shows it.
#[test]
fn catches_an_engine_that_forgets_other_changes_after_a_conflict() {
    let failure = caught_merge(|synced, remote, local, ignored, held| {
        let old: Vec<_> = remote
            .iter()
            .map(|(id, _)| (id, synced.get(id).cloned()))
            .collect();
        let is_new = |(id, node): (FileId, &Node)| {
            synced.get(id).is_none() && node.name.contains("(conflict")
        };
        let has_new_copy = remote.iter().any(is_new);
        let mut merged = engine::merge(synced, remote, local, ignored, held)?;
        if has_new_copy {
            for (id, node) in old {
                let Some(node) = node.filter(|node| Some(node) == remote.get(id)) else {
                    continue;
                };
                let (parent, name) = (node.parent, node.name);
                let _ = merged.apply(&Op::Move { id, parent, name });
            }
        }
        Ok(merged)
    });
    assert!(failure.contains("nobody disputes"), "{failure}");
}

/// Each device prefers its own changes, so both versions change places forever or never agree.
#[test]
fn catches_an_engine_that_prefers_its_own_side() {
    caught_merge(|synced, remote, local, ignored, held| {
        let mut merged = engine::merge(synced, remote, local, ignored, held)?;
        for (id, node) in local.iter() {
            let (parent, name) = (node.parent, node.name.clone());
            let _ = merged.apply(&Op::Move { id, parent, name });
        }
        Ok(merged)
    });
}

#[test]
fn catches_an_engine_that_sends_ignored_files() {
    let failure = caught_engine(Engine {
        is_ignored: |_, _, _, _, _, _, _| false,
        ..Engine::default()
    });
    assert!(failure.contains("which is ignored"), "{failure}");
}

/// A new file may wait for rules, but not for ever.
#[test]
fn catches_an_engine_that_never_stops_waiting_for_rules() {
    let failure = caught_engine(Engine {
        waits_for_rules: |_, op, _, _, _| matches!(op, Op::Create { .. }),
        ..Engine::default()
    });
    assert!(failure.contains("does not sync"), "{failure}");
}

/// What was ignored when others changed the rules stays so, also after its user allows it. This engine thinks
/// that they had allowed more before.
#[test]
fn catches_an_engine_that_lets_nobody_allow_what_was_ignored() {
    let failure = caught_engine(Engine {
        keep_ignored: |synced, remote, local, ignored, held| {
            let allowed = Rules::new(IgnoreFiles {
                gitignore: &b"!*\n".repeat(100),
                ..IgnoreFiles::default()
            });
            let said = allowed.said("a", false);
            let ignored = ignored.keys().map(|id| (*id, said)).collect();
            synced.keep_ignored(remote, local, &ignored, held);
        },
        ..Engine::default()
    });
    assert!(failure.contains("does not sync"), "{failure}");
}

/// The server never had them, so they look deleted there.
#[test]
fn catches_an_engine_that_deletes_ignored_files() {
    let failure = caught_engine(Engine {
        with_ignored: |_, merged, _, _| merged.clone(),
        ..Engine::default()
    });
    assert!(failure.contains("lost"), "{failure}");
}

/// What is ignored because of a new rule looks deleted, although it was synced before.
#[test]
fn catches_an_engine_whose_new_rules_delete_synced_files() {
    let failure = caught_engine(Engine {
        is_ignored: |_, _, rules, _, _, name, is_folder| rules.is_ignored(name, is_folder),
        ..Engine::default()
    });
    assert!(failure.contains("a rule deletes"), "{failure}");
}

/// A user moved a synced file to where it is ignored, so the others deleted it, but one of them brings
/// it back. This engine takes the ignored one for it because of the id, and does not give it another one
/// when that arrives or when it is deleted, which would be enough. Rare, so these seeds are known to have it.
#[test]
fn catches_an_engine_that_knows_ignored_files_only_by_their_id() {
    let engine = Engine {
        is_ignored: |scan, remote, rules, id, parent, name, is_folder| {
            let is_known = name != ".git" && remote.get(id).is_some();
            !is_known && scan.is_ignored(rules, id, parent, name, is_folder)
        },
        is_another: |_, _, _, _, _| false,
        gives_new_ids: false,
        ..Engine::default()
    };
    for seed in [52195, 100371, 126215] {
        let failure = check(seed, engine).expect_err("the simulator catches this engine");
        assert!(failure.contains("copies"), "{failure}");
        assert_eq!(check(seed, Engine::default()), Ok(()));
    }
}

/// The user would not know why it is missing on the other devices.
#[test]
fn catches_an_engine_that_does_not_say_what_it_ignores() {
    let failure = caught_engine(Engine {
        is_ignored: |scan, _, rules, id, parent, name, is_folder| {
            name == "b" || scan.is_ignored(rules, id, parent, name, is_folder)
        },
        ..Engine::default()
    });
    assert!(failure.contains("does not sync"), "{failure}");
}

#[test]
fn names_the_seed_of_a_panic_and_of_a_hang() {
    assert!(caught(|_, _| panic!("on purpose")).contains("panicked"));
    let hang: Plan = |_, _| loop {
        thread::park();
    };
    let engine = Engine {
        plan: hang,
        ..Engine::default()
    };
    assert_eq!(check(0, engine), Err("seed 0: hangs".into()));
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
    for wrong in [
        &["--second", "60"][..],
        &["--seconds"],
        &["--seed", "x"],
        &["--folder"],
    ] {
        assert_eq!(run(wrong), (false, String::new()), "{wrong:?}");
    }
}

/// The same histories, but the devices scan and change a real folder.
#[test]
fn the_engine_passes_on_real_folders() {
    let folder = Path::new(env!("CARGO_TARGET_TMPDIR"));
    // In the last one, a user puts a new folder in the place of another one, and a file from that into it.
    for seed in (0..100).chain([7445419526923727074]) {
        assert_eq!(check_on_disk(seed, folder), Ok(()));
    }
}
