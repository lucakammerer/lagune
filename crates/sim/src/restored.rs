//! The server of the simulator is restored from an old backup.

use oorandom::Rand64;

use crate::{
    DETOUR, Engine, World,
    disk::{Disk, Entry},
    ignored::{ENV_RULES, Paths, add, on_disk, on_server, paths, remove, with_seeds},
    server::Fault,
};

/// Two devices and the server have the same, and there is a backup of it.
fn world(engine: Engine, seed: u128, entries: &[&str]) -> World {
    let mut world = World::new(engine, 2, Rand64::new(seed));
    add(&mut world, 0, entries);
    world.users.contradicted = true;
    world.settle().unwrap();
    backup(&mut world);
    world
}

fn backup(world: &mut World) {
    world.backup = world.server.back_up();
}

/// Both devices send and get everything, which only one of them may need to do twice.
fn sync(world: &mut World) {
    world.users.contradicted = true;
    world.settle().unwrap();
}

/// The journal of the server gets longer than any that a device has seen.
fn grow(world: &mut World, device: usize) {
    let files: Vec<_> = (0..20).map(|file| format!("more/{file}={file}")).collect();
    let files: Vec<_> = files.iter().map(|file| &**file).collect();
    add(world, device, &files);
    world.catch_up(device).unwrap();
}

/// Without what [`grow`] adds.
fn all_have(world: &World, expected: &Paths) {
    let old = |mut paths: Paths| {
        paths.retain(|path| !path.starts_with("more/"));
        paths
    };
    assert_eq!(old(on_server(world)), *expected);
    for device in 0..world.disks.len() {
        assert_eq!(old(on_disk(world, device)), *expected);
    }
}

/// The device does its next step with this fault. If it is killed, it starts again at once.
fn stop(world: &mut World, device: usize, fault: Option<Fault>) {
    let World {
        rng,
        server,
        devices,
        disks,
        kept,
        ..
    } = world;
    let (device, disk) = (&mut devices[device], &mut disks[device]);
    device.sync_one(disk, server, kept, rng, fault).unwrap();
    if fault == Some(Fault::Killed) {
        device.restart(disk).unwrap();
    }
}

fn change_everything(world: &mut World, device: usize) {
    let disk = &mut world.disks[device];
    disk.relocate("moved", "there");
    disk.remove("deleted");
    disk.relocate("folder", "renamed");
    add(world, device, &["edited=1", "new=1", "renamed/new=1"]);
}

const BEFORE: [&str; 4] = ["edited=0", "moved=0", "deleted=0", "folder/x=0"];
const AFTER: [&str; 6] = [
    "edited=1",
    "there=0",
    "new=1",
    "renamed/",
    "renamed/x=0",
    "renamed/new=1",
];

/// Whoever comes first, and also if the journal has grown past what the other one has seen, or if
/// the device is killed after it noticed the restore, or never gets the answer.
#[test]
fn what_the_server_has_forgotten_is_done_again() {
    let faults = [
        None,
        Some(Fault::Killed),
        Some(Fault::RequestLost),
        Some(Fault::AnswerLate),
    ];
    let cases: [_; 16] =
        std::array::from_fn(|case| (faults[case % 4], case / 4 % 2, case / 8 == 1));
    for ((fault, first, grows), seed) in with_seeds(cases) {
        let mut world = world(Engine::default(), seed, &BEFORE);
        change_everything(&mut world, 0);
        sync(&mut world);
        world.restore();
        for device in [first, 1 - first] {
            if fault.is_some() {
                world.pull(device, None).unwrap();
                stop(&mut world, device, fault);
            }
            world.catch_up(device).unwrap();
            if grows {
                grow(&mut world, device);
            }
        }
        sync(&mut world);
        all_have(&world, &paths(&AFTER));
    }
}

/// A user takes a file out of the sync, puts another one in its place, and then swaps the two. That gets lost on
/// its way to the server, which is restored and has the first file again. The other device sends once more that
/// it was deleted, which must not take it from its user.
#[test]
fn what_is_back_in_its_place_is_not_deleted_again_after_a_restore() {
    swap_with_one_out_of_the_sync_and_restore(false);
}

/// The same, but it arrived, only the other device does not know that yet.
#[test]
fn what_was_back_on_the_server_before_that_is_not_deleted_again_either() {
    swap_with_one_out_of_the_sync_and_restore(true);
}

fn swap_with_one_out_of_the_sync_and_restore(is_sent: bool) {
    for (first, seed) in with_seeds([0, 1]) {
        let mut world = world(Engine::default(), seed, &["a=1"]);
        add(&mut world, 0, &[".git/"]);
        world.disks[0].relocate("a", ".git/a");
        add(&mut world, 0, &["a=2"]);
        sync(&mut world);
        assert_eq!(on_server(&world), paths(&["a=2"]));
        world.disks[0].relocate("a", ".git/b");
        world.disks[0].relocate(".git/a", "a");
        if is_sent {
            world.catch_up(0).unwrap();
        } else {
            world.devices[0].scan(&world.disks[0]).unwrap();
            stop(&mut world, 0, Some(Fault::RequestLost));
        }
        world.restore();
        world.catch_up(first).unwrap();
        sync(&mut world);
        // The other device still has the second file, and nobody knows any more which one came later.
        let expected = match first {
            0 => ["a=1", "a (conflict)=2"],
            _ => ["a=2", "a (conflict)=1"],
        };
        assert_eq!(on_server(&world), paths(&expected));
    }
}

/// A file is out of the sync of its user while it is deleted for the other device, and then it is back. The
/// server is restored to before all that, and the other device sends the deletion once more. That is about the
/// old file.
#[test]
fn what_was_out_of_the_sync_is_not_deleted_again_after_a_restore() {
    #[derive(Clone, Copy, PartialEq)]
    enum Deletion {
        ByThisDevice,
        ByTheOther,
        WithoutAnswer,
    }
    use Deletion::{ByTheOther, ByThisDevice, WithoutAnswer};
    let deletions = [ByThisDevice, ByTheOther, WithoutAnswer];
    let cases: [_; 6] = std::array::from_fn(|case| (deletions[case % 3], case / 3));
    for ((deletion, first), seed) in with_seeds(cases) {
        let mut world = world(Engine::default(), seed, &["a=1"]);
        add(&mut world, 1, &[".git/"]);
        world.disks[1].relocate("a", ".git/a");
        if deletion == ByTheOther {
            world.disks[0].remove("a");
        }
        if deletion == WithoutAnswer {
            world.devices[1].scan(&world.disks[1]).unwrap();
            stop(&mut world, 1, Some(Fault::AnswerLost));
            world.catch_up(0).unwrap();
        } else {
            sync(&mut world);
        }
        assert!(on_disk(&world, 0).is_empty());
        world.disks[1].relocate(".git/a", "a");
        if deletion != WithoutAnswer {
            world.catch_up(1).unwrap();
        }
        world.restore();
        world.catch_up(first).unwrap();
        sync(&mut world);
        assert_eq!(on_server(&world), paths(&["a=1"]));
    }
}

/// The device was offline since before the backup, so it has seen nothing that the server has
/// forgotten. Its user changed something too.
#[test]
fn a_device_that_was_offline_goes_on_as_if_nothing_had_happened() {
    for (is_first, seed) in with_seeds([false, true]) {
        let mut world = world(Engine::default(), seed, &BEFORE);
        change_everything(&mut world, 0);
        world.catch_up(0).unwrap();
        world.restore();
        add(&mut world, 1, &["mine=1"]);
        if is_first {
            world.catch_up(1).unwrap();
        }
        grow(&mut world, 0);
        assert!(world.devices[1].had.is_empty());
        sync(&mut world);
        let mut expected = paths(&AFTER);
        expected.extend(paths(&["mine=1"]));
        all_have(&world, &expected);
    }
}

/// Device 0 notices the restore and sends its file again. Device 1 has seen just that before, so it goes on
/// as if nothing had happened, and sends that the file is deleted. Then the server is restored once more, and
/// nobody has the file any more. That is right if its user had deleted it before device 0 noticed anything.
/// The simulator has to call everything else a loss.
#[test]
fn only_what_a_user_has_deleted_may_be_gone_after_a_restore() {
    for (is_deleted, seed) in with_seeds([false, true]) {
        let mut world = world(Engine::default(), seed, &["x=0"]);
        add(&mut world, 0, &["a=1"]);
        sync(&mut world);
        world.restore();
        if is_deleted {
            world.disks[1].remove("a");
        }
        world.pull(0, None).unwrap();
        world.step(0, None).unwrap();
        assert!(on_server(&world).contains("a=1"));
        // No user does this, so it is like a mistake of the engine.
        world.disks[1].remove("a");
        world.catch_up(1).unwrap();
        world.pull(0, None).unwrap();
        world.restore();
        world.step(0, None).unwrap();
        assert!(!on_disk(&world, 0).contains("a=1"));
        let result = world.settle();
        if is_deleted {
            assert_eq!(result, Ok(()));
        } else {
            assert!(result.is_err_and(|it| it.ends_with("which a device still had")));
        }
    }
}

/// The user of device 1 has deleted the file, but nobody has sent that. So nothing else than a mistake can
/// take it from device 0.
#[test]
fn what_a_user_has_deleted_is_not_gone_elsewhere_before_that_is_sent() {
    for ((), seed) in with_seeds([()]) {
        let mut world = world(Engine::default(), seed, &["x=0"]);
        add(&mut world, 0, &["a=1"]);
        sync(&mut world);
        world.restore();
        world.disks[1].remove("a");
        world.pull(0, None).unwrap();
        world.step(0, None).unwrap();
        assert!(on_server(&world).contains("a=1"));
        world.restore();
        // No user does this, so it is like a mistake of the engine.
        world.disks[0].remove("a");
        let result = world.settle();
        assert!(result.is_err_and(|it| it.ends_with("which a device still had")));
    }
}

/// Device 0 still has version 1, and the user of device 1 has deleted it. But the server is restored again, so
/// device 1 only sends that version 0 is deleted. Device 0 has to keep its version nevertheless.
#[test]
fn a_deletion_of_an_older_version_does_not_count_for_a_later_one() {
    for ((), seed) in with_seeds([()]) {
        let mut world = world(Engine::default(), seed, &["a=0"]);
        add(&mut world, 0, &["a=1"]);
        sync(&mut world);
        world.restore();
        world.disks[1].remove("a");
        world.pull(0, None).unwrap();
        world.step(0, None).unwrap();
        assert!(on_server(&world).contains("a=1"));
        world.restore();
        world.catch_up(1).unwrap();
        assert_eq!(on_server(&world), Paths::new());
        // No user does this, so it is like a mistake of the engine.
        world.disks[0].remove("a");
        let result = world.settle();
        assert!(result.is_err_and(|it| it.ends_with("which a device still had")));
    }
}

/// The user of device 0 has replaced version 1. The server forgets that before device 1 hears of it, so device 1
/// sends version 1 again. The user deletes the file, the server forgets that as well, and nobody has version 1
/// any more. That is right, but only if a user did all that.
#[test]
fn what_a_user_had_replaced_before_a_restore_may_be_gone() {
    for (by_user, seed) in with_seeds([true, false]) {
        let mut world = world(Engine::default(), seed, &["x=0"]);
        add(&mut world, 1, &["a=1"]);
        sync(&mut world);
        let change = |world: &mut World, bytes: Option<&[u8]>| {
            let mut changed = world.disks[0].clone();
            let id = changed.remove("a").unwrap().id;
            if bytes.is_some() {
                let bytes = bytes.map(Vec::from);
                changed.put("a".into(), Entry { id, bytes });
            }
            if by_user {
                world.change_to(0, changed).unwrap();
            } else {
                // Like a mistake of the engine.
                world.disks[0] = changed;
            }
        };
        change(&mut world, Some(b"2"));
        world.catch_up(0).unwrap();
        world.restore();
        world.catch_up(1).unwrap();
        assert!(on_server(&world).contains("a=1"));
        change(&mut world, None);
        world.catch_up(0).unwrap();
        world.pull(1, None).unwrap();
        world.restore();
        while on_disk(&world, 1).contains("a=1") {
            assert_eq!(world.step(1, None), Ok(true));
        }
        let result = world.settle();
        if by_user {
            assert_eq!(result, Ok(()));
        } else {
            assert!(result.is_err_and(|it| it.ends_with("which a device still had")));
        }
    }
}

/// Device 1 replaces version 1, and the server forgets the file. So device 2 makes a conflict copy of version 1,
/// and its user deletes that, or replaces it while the file itself still is version 1 there. Device 0 has
/// version 1 too and knows of the copy, but its disk is full, and then the server forgets the copy as well.
/// Nobody has version 1 any more. That is right, but only if a user did it.
#[test]
fn a_copy_that_a_user_had_changed_before_a_restore_may_be_gone() {
    let cases = [(true, false), (true, true), (false, false), (false, true)];
    for ((by_user, is_replaced), seed) in with_seeds(cases) {
        let mut world = World::new(Engine::default(), 3, Rand64::new(seed));
        add(&mut world, 0, &["x=0"]);
        sync(&mut world);
        backup(&mut world);
        add(&mut world, 1, &["a=1"]);
        sync(&mut world);
        add(&mut world, 1, &["a=2"]);
        world.restore();
        world.catch_up(1).unwrap();
        backup(&mut world);
        let expected = if is_replaced {
            // It makes the copy and sends that, but has no space for version 2.
            world.pull(2, None).unwrap();
            world.step(2, None).unwrap();
            world.step(2, Some(Fault::DiskFull)).unwrap();
            paths(&["a=1", "a (conflict)=3", "x=0"])
        } else {
            world.catch_up(2).unwrap();
            paths(&["a=2", "x=0"])
        };
        assert!(on_server(&world).contains("a (conflict)=1"));
        let mut changed = world.disks[2].clone();
        let id = changed.remove("a (conflict)").unwrap().id;
        if is_replaced {
            let bytes = Some("3".into());
            changed.put("a (conflict)".into(), Entry { id, bytes });
        }
        if by_user {
            world.change_to(2, changed).unwrap();
        } else {
            // Like a mistake of the engine.
            world.disks[2] = changed;
        }
        assert_eq!(on_disk(&world, 2), expected);
        world.pull(0, None).unwrap();
        world.step(0, Some(Fault::DiskFull)).unwrap();
        while on_disk(&world, 2).contains("a=1") {
            assert_eq!(world.step(2, None), Ok(true));
        }
        world.restore();
        while on_disk(&world, 0).contains("a=1") {
            assert_eq!(world.step(0, None), Ok(true));
        }
        let result = world.settle();
        if by_user {
            assert_eq!(result, Ok(()));
        } else {
            assert!(result.is_err_and(|it| it.ends_with("which a device still had")));
        }
    }
}

/// The user moves a file to `.env`, but that request is late. Then there is a rule for `.env` and something else
/// in its place, which stays here. The server gets the late request only after a restore, so it has a `.env`
/// again. The one here is still no new version of it.
#[test]
fn what_is_ignored_is_not_sent_if_a_request_is_late_after_a_restore() {
    for ((), seed) in with_seeds([()]) {
        let mut world = world(Engine::default(), seed, &["b=1"]);
        world.disks[0].relocate("b", ".env");
        world.devices[0].scan(&world.disks[0]).unwrap();
        world.step(0, Some(Fault::RequestLate)).unwrap();
        world.disks[0].remove(".env");
        add(&mut world, 0, &[ENV_RULES, ".env=private"]);
        world.catch_up(0).unwrap();
        world.restore();
        world.deliver_late().unwrap();
        assert_eq!(on_server(&world), paths(&[".env=1"]));
        assert_eq!(world.settle(), Ok(()));
        let is_private = |path: &String| path.ends_with("=private");
        assert!(on_disk(&world, 0).iter().any(is_private));
        assert!(!on_server(&world).iter().any(is_private));
    }
}

/// Device 1 edits a file that the restored server still has, and sends that before device 0 notices anything.
/// So the old version is only out of date there. Its disk is full, and the server is restored from a backup
/// without the file before there is space again. Then nobody has the old version any more, and that is right.
#[test]
fn what_is_only_out_of_date_may_be_gone_after_a_restore() {
    for ((), seed) in with_seeds([()]) {
        let mut world = world(Engine::default(), seed, &["x=0"]);
        let first = world.backup.clone();
        add(&mut world, 1, &["a=old"]);
        sync(&mut world);
        backup(&mut world);
        add(&mut world, 1, &["x=1"]);
        sync(&mut world);
        world.restore();
        add(&mut world, 1, &["a=new"]);
        world.catch_up(1).unwrap();
        world.pull(0, None).unwrap();
        world.step(0, Some(Fault::DiskFull)).unwrap();
        assert!(on_disk(&world, 0).contains("a=old"));
        world.backup = first;
        world.restore();
        world.catch_up(1).unwrap();
        while on_disk(&world, 0).contains("a=old") {
            assert_eq!(world.step(0, None), Ok(true));
        }
        assert_eq!(world.settle(), Ok(()));
        all_have(&world, &paths(&["a=new", "x=1"]));
    }
}

/// Both versions are newer than the backup, and nobody can tell any more which one came first.
#[test]
fn a_device_with_an_older_version_keeps_it() {
    for (first, seed) in with_seeds([0, 1]) {
        let mut world = world(Engine::default(), seed, &["a=0"]);
        add(&mut world, 0, &["a=1", "b=1"]);
        sync(&mut world);
        add(&mut world, 0, &["a=2", "b=2"]);
        world.catch_up(0).unwrap();
        world.restore();
        grow(&mut world, first);
        sync(&mut world);
        let (now, conflict) = if first == 0 { (2, 1) } else { (1, 2) };
        let expected = ["a", "b"].map(|name| {
            let versions = [
                format!("{name}={now}"),
                format!("{name} (conflict)={conflict}"),
            ];
            Paths::from(versions)
        });
        all_have(&world, &expected.into_iter().flatten().collect());
    }
}

/// However many devices have the same old version, there is one copy of it.
#[test]
fn several_devices_with_an_older_version_make_one_copy() {
    for (first, seed) in with_seeds([0, 1, 3]) {
        let mut world = World::new(Engine::default(), 4, Rand64::new(seed));
        add(&mut world, 0, &["a=0"]);
        sync(&mut world);
        backup(&mut world);
        add(&mut world, 0, &["a=1"]);
        sync(&mut world);
        add(&mut world, 0, &["a=2"]);
        world.catch_up(0).unwrap();
        world.restore();
        grow(&mut world, first);
        sync(&mut world);
        let versions = match first {
            0 => ["a=2", "a (conflict)=1"],
            _ => ["a=1", "a (conflict)=2"],
        };
        all_have(&world, &paths(&versions));
    }
}

/// The other device knows what the first one did, but has not done all of it when the server is
/// restored. What is missing there must not look like a deletion by its user, nor an old version like
/// an edit. The backup can have the changes too.
#[test]
fn what_was_still_on_its_way_does_not_undo_anything() {
    let cases: [_; 32] = std::array::from_fn(|case| (case % 8, case / 8 % 2, case / 16 == 1));
    for ((steps, first, is_known), seed) in with_seeds(cases) {
        let mut world = world(Engine::default(), seed, &BEFORE);
        change_everything(&mut world, 0);
        world.catch_up(0).unwrap();
        if is_known {
            backup(&mut world);
        }
        world.devices[1].scan(&world.disks[1]).unwrap();
        world.pull(1, None).unwrap();
        for _ in 0..steps {
            world.step(1, None).unwrap();
        }
        // Something that is not in the backup, so that this device notices too.
        add(&mut world, 0, &["last=1"]);
        world.catch_up(0).unwrap();
        world.pull(1, None).unwrap();
        world.restore();
        grow(&mut world, first);
        sync(&mut world);
        let mut expected = paths(&AFTER);
        expected.extend(paths(&["last=1"]));
        all_have(&world, &expected);
    }
}

/// Another file has the place, or the same one is ignored now, since the version in the backup. Neither
/// may be taken for a new version of what was synced.
#[test]
fn what_became_ignored_after_the_backup_is_not_sent() {
    type Change = fn(&mut Disk);
    let cases: [(&[&str], [Change; 2], &[&str]); 5] = [
        (
            &[".env=0"],
            [|disk| disk.relocate(".env", "kept"), |_| {}],
            &["kept=0"],
        ),
        (&[".env=0"], [|disk| drop(disk.remove(".env")), |_| {}], &[]),
        // The file itself, first where nobody looks.
        (
            &["a=0"],
            [
                |disk| disk.relocate("a", "out/a"),
                |disk| disk.relocate("out/a", ".env"),
            ],
            &[],
        ),
        (
            &["a=0"],
            [|disk| disk.relocate("a", "out/.env"), |_| {}],
            &[],
        ),
        // Only the rules are new.
        (&["a=0"], [|_| {}, |_| {}], &["a=0"]),
    ];
    let cases: [_; 15] = std::array::from_fn(|case| (cases[case % 5], case / 5));
    for (((before, changes, after), noticed), seed) in with_seeds(cases) {
        let mut world = world(Engine::default(), seed, before);
        if after != ["a=0"] {
            add(&mut world, 0, &[ENV_RULES]);
            sync(&mut world);
            backup(&mut world);
        }
        add(&mut world, 0, &[ENV_RULES, "out/"]);
        for change in changes {
            change(&mut world.disks[0]);
            sync(&mut world);
        }
        add(&mut world, 0, &[".env=secret", "out/.env=secret"]);
        if noticed > 0 {
            sync(&mut world);
        }
        world.restore();
        if noticed == 2 {
            grow(&mut world, 1);
        }
        sync(&mut world);
        assert!(!world.kept.contains(&b"secret"[..]));
        let mut expected = paths(after);
        expected.insert(ENV_RULES.into());
        let mut now = on_server(&world);
        now.retain(|path| !path.starts_with("more/"));
        assert_eq!(now, expected);
        for path in [".env", "out/.env"] {
            assert!(world.disks[0].get(path).is_some(), "{path}");
        }
    }
}

/// Its user had taken a file out of the sync and puts it where the rules of another user forbid it, which
/// this device does not have yet. The backup still has the file, but that does not make it a new version.
#[test]
fn what_was_deleted_after_the_backup_follows_the_rules_of_others() {
    for (is_folder, seed) in with_seeds([false, true]) {
        let (old, secret) = match is_folder {
            true => ("a/", "web/.env/x"),
            false => ("a=0", "web/.env"),
        };
        let mut world = world(Engine::default(), seed, &[".gitignore=out", "web/x=0", old]);
        add(&mut world, 0, &["out/"]);
        world.disks[0].relocate("a", "out/a");
        sync(&mut world);
        world.restore();
        add(&mut world, 1, &["web/.gitignore=.env"]);
        world.catch_up(1).unwrap();
        world.disks[0].relocate("out/a", "web/.env");
        add(&mut world, 0, &[&format!("{secret}=secret")]);
        world.catch_up(0).unwrap();
        sync(&mut world);
        assert!(world.disks[0].has(b"secret"));
        assert!(!world.kept.contains(&b"secret"[..]), "seed {seed}");
    }
}

/// `.env` stays ignored without a rule, and its folder is ignored by now. Its user puts it in the place of
/// something synced and saves it anew, before the device notices the restore. So the old one is a new version
/// of what was there, which says nothing about its place in the ignored folder.
#[test]
fn what_stays_ignored_in_an_ignored_folder_does_so_after_a_restore() {
    for (hidden, seed) in with_seeds([".git", "out/web"]) {
        let entries = [
            ".cloudignore=out",
            "web/x=0",
            "web/.gitignore=.env",
            "backup=0",
        ];
        let mut world = world(Engine::default(), seed, &entries);
        add(&mut world, 1, &["web/.env=old", "out/"]);
        world.catch_up(1).unwrap();
        world.disks[0].remove("web/.gitignore");
        sync(&mut world);
        backup(&mut world);
        world.disks[1].relocate("web", hidden);
        sync(&mut world);
        world.restore();
        world.disks[1].remove("backup");
        world.disks[1].relocate(&format!("{hidden}/.env"), "backup");
        add(&mut world, 1, &[&format!("{hidden}/.env=secret")]);
        world.catch_up(1).unwrap();
        world.disks[1].relocate(hidden, "back");
        world.catch_up(1).unwrap();
        sync(&mut world);
        assert!(world.disks[1].has(b"secret"));
        assert!(
            !world.kept.contains(&b"secret"[..]),
            "{hidden}, seed {seed}"
        );
    }
}

/// The same in a folder that everybody sees. Then what is saved in the old place stays ignored.
#[test]
fn what_stays_ignored_does_so_when_the_old_one_replaced_something_before_a_restore() {
    for (first, seed) in with_seeds([0, 1]) {
        let entries = ["web/x=0", "web/.gitignore=.env", "backup=0"];
        let mut world = world(Engine::default(), seed, &entries);
        add(&mut world, 1, &["web/.env=old"]);
        world.catch_up(1).unwrap();
        world.disks[0].remove("web/.gitignore");
        sync(&mut world);
        backup(&mut world);
        add(&mut world, 0, &["later=0"]);
        sync(&mut world);
        world.restore();
        world.disks[1].remove("backup");
        world.disks[1].relocate("web/.env", "backup");
        add(&mut world, 1, &["web/.env=secret"]);
        for device in [first, 1 - first] {
            world.catch_up(device).unwrap();
        }
        sync(&mut world);
        assert!(world.disks[1].has(b"secret"));
        let is_kept = world.kept.contains(&b"secret"[..]);
        assert!(!is_kept, "device {first} first, seed {seed}");
    }
}

/// Two ignored files made room. Their user puts the first one in the place of the second one, and something
/// synced in the place of the first one. The server has forgotten that one, another device sends it again and
/// then deletes it, so it gets a new id here. It is still not what had to stay ignored in its place.
#[test]
fn what_was_synced_is_sent_with_a_new_id_from_the_place_of_something_ignored() {
    for ((), seed) in with_seeds([()]) {
        let mut world = world(Engine::default(), seed, &["x=0"]);
        let rules = ".laguneignore=.env\nkey\n.laguneignore";
        add(&mut world, 1, &[rules, ".env=secret", "key=old", ".git/"]);
        world.catch_up(1).unwrap();
        add(&mut world, 0, &[".env=shared", "key=shared"]);
        sync(&mut world);
        backup(&mut world);
        for file in ["y=1", "a=1"] {
            add(&mut world, 0, &[file]);
            sync(&mut world);
        }
        world.restore();
        // Otherwise the server tells device 1 just what it has seen before.
        world.disks[0].remove("y");
        world.catch_up(0).unwrap();
        world.disks[0].remove("a");
        world.catch_up(0).unwrap();
        world.disks[1].relocate("key (conflict)", ".git/key");
        world.disks[1].relocate(".env (conflict)", "key (conflict)");
        world.disks[1].relocate("a", ".env (conflict)");
        sync(&mut world);
        let expected = [
            "x=0",
            "y=1",
            ".env=shared",
            "key=shared",
            ".env (conflict)=1",
        ];
        assert_eq!(on_server(&world), paths(&expected));
    }
}

/// The user deletes a folder and gives its place to another one, which the server has forgotten. Only the
/// old one had an `.env` that was synced before there was a rule, so the new one is ignored.
#[test]
fn what_is_new_in_a_folder_in_the_place_of_another_follows_the_rules_after_a_restore() {
    for (first, seed) in with_seeds([0, 1]) {
        let mut world = world(Engine::default(), seed, &["old/.env=0"]);
        add(&mut world, 0, &[ENV_RULES]);
        sync(&mut world);
        backup(&mut world);
        add(&mut world, 0, &["new/x=0"]);
        sync(&mut world);
        remove(&mut world.disks[1], "old");
        world.disks[1].relocate("new", "old");
        add(&mut world, 1, &["old/.env=secret"]);
        world.restore();
        for device in [first, 1 - first] {
            world.catch_up(device).unwrap();
        }
        sync(&mut world);
        assert!(world.disks[1].has(b"secret"));
        let is_kept = world.kept.contains(&b"secret"[..]);
        assert!(!is_kept, "device {first} first, seed {seed}");
    }
}

/// `.env` was sent before there was a rule, and the server has forgotten both.
#[test]
fn what_was_synced_against_a_rule_stays_synced() {
    for (is_saved_anew, seed) in with_seeds([false, true]) {
        let mut world = world(Engine::default(), seed, &["a=0"]);
        add(&mut world, 0, &[".env=1"]);
        sync(&mut world);
        add(&mut world, 0, &[ENV_RULES]);
        sync(&mut world);
        if is_saved_anew {
            world.disks[1].remove(".env");
        }
        add(&mut world, 1, &[".env=2"]);
        world.restore();
        sync(&mut world);
        // If the first device sends both in the same order as before, the history is the same again.
        // Otherwise the backup has no version from before both.
        let versions: &[_] = match on_server(&world).contains(".env=2") {
            true => &["a=0", ENV_RULES, ".env=2"],
            false => &["a=0", ENV_RULES, ".env=1", ".env (conflict)=2"],
        };
        all_have(&world, &paths(versions));
    }
}

/// Its user has also deleted the folder and made it again, as every build does. Then only its name says
/// that this is the same one.
#[test]
fn what_was_synced_against_a_rule_stays_synced_in_a_folder_that_was_made_again() {
    for (first, seed) in with_seeds([0, 1]) {
        let mut world = world(Engine::default(), seed, &["web/x=0"]);
        add(&mut world, 0, &["web/.env=1"]);
        sync(&mut world);
        add(&mut world, 0, &[ENV_RULES]);
        sync(&mut world);
        remove(&mut world.disks[1], "web");
        add(&mut world, 1, &["web/x=0", "web/.env=2"]);
        world.restore();
        for device in [first, 1 - first] {
            world.catch_up(device).unwrap();
        }
        sync(&mut world);
        for disk in &world.disks {
            assert!(disk.has(b"2"), "device {first} first, seed {seed}");
        }
    }
}

/// The names were being swapped when the server was restored. The rule does not apply to what was synced
/// before it, so neither to the temporary name of such a file.
#[test]
fn what_was_synced_against_a_rule_stays_synced_on_a_detour() {
    let cases: [_; 4] = std::array::from_fn(|case| (case % 2 + 1, case / 2));
    for ((steps, first), seed) in with_seeds(cases) {
        let mut world = world(Engine::default(), seed, &["a=0"]);
        add(&mut world, 0, &["web/b=1", "web/c=2"]);
        sync(&mut world);
        add(&mut world, 0, &[".gitignore=web"]);
        sync(&mut world);
        world.disks[0].swap("web/b", "web/c");
        world.catch_up(0).unwrap();
        world.devices[1].scan(&world.disks[1]).unwrap();
        world.pull(1, None).unwrap();
        for _ in 0..steps {
            world.step(1, None).unwrap();
        }
        let is_on_detour = |path: &String| path.contains(DETOUR);
        assert!(on_disk(&world, 1).iter().any(is_on_detour));
        world.restore();
        world.catch_up(first).unwrap();
        sync(&mut world);
        let now = on_server(&world);
        assert!(!now.iter().any(is_on_detour), "{now:?}");
        all_have(&world, &now);
        for bytes in [b"1", b"2"] {
            assert!(world.disks[0].has(bytes), "{now:?}");
        }
    }
}

/// The names were being swapped, so one file has a temporary one that nobody chose.
#[test]
fn a_file_on_a_detour_has_its_name_back() {
    let cases: [_; 8] = std::array::from_fn(|case| (case % 4, case / 4));
    for ((steps, first), seed) in with_seeds(cases) {
        let mut world = world(Engine::default(), seed, &["a=0", "b=1"]);
        world.disks[0].swap("a", "b");
        world.catch_up(0).unwrap();
        world.devices[1].scan(&world.disks[1]).unwrap();
        world.pull(1, None).unwrap();
        for _ in 0..steps {
            world.step(1, None).unwrap();
        }
        let mut names = on_disk(&world, 1).into_iter();
        let is_on_detour = names.any(|name| name.starts_with(DETOUR));
        assert_eq!(is_on_detour, [1, 2].contains(&steps));
        world.restore();
        world.catch_up(first).unwrap();
        sync(&mut world);
        let mut expected = paths(&["a=1", "b=0"]);
        if steps == 2 && first == 1 {
            // It had done only one of the two moves, whose new name is still taken on the server.
            let halves =
                [["a (conflict)=1", "b=0"], ["a=1", "b (conflict)=0"]].map(|it| paths(&it));
            expected = halves
                .into_iter()
                .find(|it| *it == on_server(&world))
                .unwrap();
        }
        all_have(&world, &expected);
    }
}

/// Two files in different folders have swapped places, which the restored server has forgotten. The device sends
/// the detour again, but then its user has given that file another name. So the last that the other device has
/// in common with the server is the detour. It has done only that part too when the file is deleted. It keeps the
/// file, because the forgotten move counts as one by its user, but with a name that a user gave it.
#[test]
fn a_detour_that_is_sent_again_names_nothing() {
    let mut detours = 0;
    let cases: [_; 4] = std::array::from_fn(|case| case);
    for (steps, seed) in with_seeds(cases) {
        let mut world = world(Engine::default(), seed, &["a=0", "d/b=1", "d/c=2"]);
        world.disks[0].swap("a", "d/b");
        sync(&mut world);
        world.restore();
        world.disks[0].swap("d/b", "d/c");
        world.catch_up(0).unwrap();
        world.devices[1].scan(&world.disks[1]).unwrap();
        world.pull(1, None).unwrap();
        for _ in 0..steps {
            world.step(1, None).unwrap();
        }
        let mut items = world.disks[1].iter();
        let on_detour = items.find(|(path, _)| path.contains(DETOUR));
        let on_detour = on_detour.map(|(_, entry)| entry.id);
        drop(items);
        if let Some(id) = on_detour {
            let mut items = world.disks[0].iter();
            let path = items.find(|(_, entry)| entry.id == id).unwrap().0;
            let path = path.to_string();
            drop(items);
            world.disks[0].remove(&path);
            detours += 1;
        }
        world.catch_up(0).unwrap();
        sync(&mut world);
        let now = on_server(&world);
        assert!(!now.iter().any(|path| path.contains(DETOUR)), "{now:?}");
        all_have(&world, &now);
    }
    assert!(detours > 0);
}

/// The user had deleted the rules after the backup and writes new ones. The device sends both at once, so
/// it must not wait until it has the old ones again. No other device is there to delete those.
#[test]
fn new_rules_do_not_wait_for_deleted_ones_that_are_back() {
    for ((), seed) in with_seeds([()]) {
        let mut world = world(Engine::default(), seed, &["a=0", ENV_RULES]);
        world.disks[0].remove(".gitignore");
        sync(&mut world);
        world.restore();
        add(&mut world, 0, &[".gitignore=other", "new=1"]);
        world.catch_up(0).unwrap();
        let expected = paths(&["a=0", ".gitignore=other", "new=1"]);
        assert_eq!(on_server(&world), expected);
        sync(&mut world);
        all_have(&world, &expected);
    }
}

/// Something is on a detour, and its user puts it where it is ignored. Then the server is restored to before it
/// had that. When its user has put it back, it has the name again that a user gave it.
#[test]
fn what_left_the_sync_on_a_detour_has_its_name_back_after_a_restore() {
    let mut detours = 0;
    let cases = [("a=0", 0), ("a=0", 1), ("a/x=0", 0), ("a/x=0", 1)];
    for ((entry, first), seed) in with_seeds(cases) {
        let mut world = world(Engine::default(), seed, &[]);
        add(&mut world, 0, &[entry, &entry.replace('a', "b")]);
        sync(&mut world);
        world.disks[0].swap("a", "b");
        world.catch_up(0).unwrap();
        world.devices[1].scan(&world.disks[1]).unwrap();
        world.pull(1, None).unwrap();
        world.step(1, None).unwrap();
        let mut paths = world.disks[1].iter().map(|(path, _)| path);
        let on_detour = paths.find(|path| path.starts_with(DETOUR) && !path.contains('/'));
        let Some(detour) = on_detour.map(str::to_string) else {
            continue;
        };
        drop(paths);
        detours += 1;
        add(&mut world, 1, &[".git/"]);
        let hidden = format!(".git/{detour}");
        world.disks[1].relocate(&detour, &hidden);
        world.restore();
        for device in [first, 1 - first] {
            world.catch_up(device).unwrap();
        }
        world.disks[1].relocate(&hidden, &detour);
        sync(&mut world);
        let now = on_server(&world);
        assert!(!now.iter().any(|path| path.contains(DETOUR)), "{now:?}");
    }
    assert!(detours > 0);
}

/// Others give the rules another name. They are on a detour here when the server is restored to before that, and
/// for a while nothing here can get a new name. Then others send the same again. What was ignored here stays so.
#[test]
fn what_is_ignored_stays_so_while_its_rules_are_stuck_on_a_detour_after_a_restore() {
    let mut detours = 0;
    for ((), seed) in with_seeds([()]) {
        let mut world = world(Engine::default(), seed, &[".gitignore=.env", "a=0"]);
        add(&mut world, 1, &[".env=secret"]);
        sync(&mut world);
        world.disks[0].swap(".gitignore", "a");
        world.catch_up(0).unwrap();
        world.devices[1].scan(&world.disks[1]).unwrap();
        world.pull(1, None).unwrap();
        world.step(1, None).unwrap();
        if world.disks[1].get(".gitignore").is_some() {
            continue;
        }
        detours += 1;
        world.restore();
        while world.step(1, Some(Fault::NamesFail)).unwrap() {}
        sync(&mut world);
        assert_eq!(on_server(&world), paths(&[".gitignore=0", "a=.env"]));
        assert!(!world.kept.contains(&b"secret"[..]));
        assert!(world.disks[1].has(b"secret"));
    }
    assert!(detours > 0);
}
