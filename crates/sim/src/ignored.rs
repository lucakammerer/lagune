//! Ignored files on the simulator's devices.

use std::collections::BTreeSet;

use engine::FileId;
use oorandom::Rand64;

use crate::{
    DETOUR, Engine, World,
    disk::{Disk, Entry},
    server::Fault,
};

fn world(seed: u128) -> World {
    World::new(Engine::default(), 2, Rand64::new(seed))
}

/// Writes `path=bytes`, or creates the folder `path/`, with the folders above.
pub fn add(world: &mut World, device: usize, entries: &[&str]) {
    for entry in entries {
        let (path, bytes) = match entry.split_once('=') {
            Some((path, bytes)) => (path, Some(bytes.as_bytes().to_vec())),
            None => (entry.trim_end_matches('/'), None),
        };
        let disk = &mut world.disks[device];
        for (slash, _) in path.match_indices('/') {
            disk.create(path[..slash].into(), None, &mut world.rng);
        }
        match disk.get(path).map(|entry| entry.id) {
            Some(id) => drop(disk.put(path.into(), Entry { id, bytes })),
            None => disk.create(path.into(), bytes, &mut world.rng),
        }
    }
}

pub fn remove(disk: &mut Disk, folder: &str) {
    let paths: Vec<_> = disk.iter().map(|(path, _)| path.to_string()).collect();
    let within = format!("{folder}/");
    for path in paths {
        if path == folder || path.starts_with(&within) {
            disk.remove(&path);
        }
    }
}

/// Saves `path=bytes` as a new file. Some programs keep the old one with another name.
fn save(world: &mut World, device: usize, entry: &str, has_backup: bool) {
    let (path, _) = entry.split_once('=').unwrap();
    if has_backup {
        world.disks[device].relocate(path, &format!("{path}~"));
    } else {
        world.disks[device].remove(path);
    }
    add(world, device, &[entry]);
}

/// One device syncs until it has nothing left to do. It is often killed before it records what it
/// did, or starts again after that.
fn catch_up(world: &mut World, device: usize) {
    world.devices[device].scan(&world.disks[device]).unwrap();
    world.pull(device, None).unwrap();
    for _ in 0..200 {
        let luck = world.rng.rand_range(0..4);
        let fault = (luck == 0).then_some(Fault::Killed);
        let World {
            rng,
            server,
            devices,
            disks,
            kept,
            ..
        } = &mut *world;
        let (device, disk) = (&mut devices[device], &mut disks[device]);
        let is_done = !device.sync_one(disk, server, kept, rng, fault).unwrap();
        if luck < 2 {
            device.restart(disk).unwrap();
        }
        if is_done {
            return;
        }
    }
    panic!("no end");
}

/// Everything gets to the server and to both devices, and then nothing is left to do.
fn sync(world: &mut World) {
    for device in [0, 1, 0, 1] {
        catch_up(world, device);
    }
    assert_eq!([0, 1].map(|device| world.catch_up(device)), [Ok(0), Ok(0)]);
}

/// What is killed when, and which side syncs first, depends on the seed.
pub fn with_seeds<T: Copy, const N: usize>(cases: [T; N]) -> impl Iterator<Item = (T, u128)> {
    let cases = cases.into_iter();
    cases.flat_map(|case| (0..32).map(move |seed| (case, seed)))
}

pub type Paths = BTreeSet<String>;

fn entry(path: &str, bytes: Option<&[u8]>) -> String {
    match bytes {
        Some(bytes) => format!("{path}={}", String::from_utf8_lossy(bytes)),
        None => format!("{path}/"),
    }
}

pub fn on_disk(world: &World, device: usize) -> Paths {
    let entries = world.disks[device].iter();
    entries
        .map(|(path, it)| entry(path, it.bytes.as_deref()))
        .collect()
}

pub fn on_server(world: &World) -> Paths {
    let paths = world.server.paths();
    let entries = paths.iter().map(|(path, bytes)| entry(path, *bytes));
    entries.collect()
}

pub fn paths(paths: &[&str]) -> Paths {
    paths.iter().map(|path| path.to_string()).collect()
}

/// The index of a repository, see `gitformat-index(5)`. Nothing but the paths matters.
fn index(tracked: &[&str]) -> Vec<u8> {
    let mut index = b"DIRC\0\0\0\x02".to_vec();
    index.extend((tracked.len() as u32).to_be_bytes());
    for path in tracked {
        index.extend([0; 60]);
        index.extend((path.len() as u16).to_be_bytes());
        index.extend(path.as_bytes());
        index.extend(vec![0; 8 - (62 + path.len()) % 8]);
    }
    index.extend([0; 20]);
    index
}

/// Both users installed the packages. The first one patched one and added it to Git, so it is part
/// of the project. That must neither send the other packages nor get those of the second user out
/// of their place, or the project would no longer run there.
#[test]
fn a_repository_syncs_only_its_source_files() {
    for seed in 0..8 {
        let mut world = world(seed);
        add(
            &mut world,
            0,
            &["p/.gitignore=node_modules/\n", "p/src/main.js=0"],
        );
        sync(&mut world);
        add(
            &mut world,
            1,
            &[
                "p/node_modules/left/x.js=of 1",
                "p/node_modules/patched/readme=of 1",
            ],
        );
        add(
            &mut world,
            0,
            &[
                "p/src/new.js=1",
                "p/node_modules/left/x.js=of 0",
                "p/node_modules/patched/x.js=patched",
                "p/node_modules/patched/readme=of 0",
                "p/.git/index",
            ],
        );
        let id = FileId(1);
        let bytes = Some(index(&[
            ".gitignore",
            "node_modules/patched/x.js",
            "src/main.js",
        ]));
        world.disks[0].put("p/.git/index".into(), Entry { id, bytes });
        let before = on_disk(&world, 0);
        sync(&mut world);

        let mut expected = paths(&[
            "p/",
            "p/.gitignore=node_modules/\n",
            "p/node_modules/",
            "p/node_modules/patched/",
            "p/node_modules/patched/x.js=patched",
            "p/src/",
            "p/src/main.js=0",
            "p/src/new.js=1",
        ]);
        assert_eq!(on_server(&world), expected);
        assert_eq!(on_disk(&world, 0), before);
        expected.extend(paths(&[
            "p/node_modules/left/",
            "p/node_modules/left/x.js=of 1",
            "p/node_modules/patched/readme=of 1",
        ]));
        assert_eq!(on_disk(&world, 1), expected);

        // It is part of the project on this device as well, even without the index.
        add(&mut world, 1, &["p/node_modules/patched/x.js=again"]);
        sync(&mut world);
        assert!(world.disks[0].has(b"again"));
    }
}

/// What is synced already stays synced, also if a program saves it as a new file, or if the folder
/// or the file gets another name.
#[test]
fn a_new_rule_deletes_nothing() {
    let rules = [
        ".gitignore=*.log\nout/\n",
        ".cloudignore=*.log\nout/\n",
        ".laguneignore=*.log\nout/\n",
    ];
    for (rules, seed) in with_seeds(rules) {
        let mut world = world(seed);
        add(&mut world, 0, &["d/a.log=0", "d/b.log=0", "out/x=0"]);
        sync(&mut world);
        add(&mut world, 0, &[rules, "d/new.log=0", "out/new=0"]);
        sync(&mut world);
        let mut expected = paths(&["d/", "d/a.log=0", "d/b.log=0", "out/", "out/x=0", rules]);
        assert_eq!(on_server(&world), expected);
        assert_eq!(on_disk(&world, 1), expected);

        // The other device follows the rule too.
        world.disks[1].remove("d/a.log");
        add(&mut world, 1, &["d/a.log=saved", "d/other.log=1"]);
        world.disks[0].relocate("d/b.log", "d/c.log");
        // No rule matches the new name, so what was ignored in it is synced from now on.
        world.disks[0].relocate("out", "moved");
        sync(&mut world);
        expected = paths(&[
            "d/",
            "d/a.log=saved",
            "d/c.log=0",
            "moved/",
            "moved/new=0",
            "moved/x=0",
            rules,
        ]);
        assert_eq!(on_server(&world), expected);
        expected.insert("d/other.log=1".into());
        assert_eq!(on_disk(&world, 1), expected);
        assert!(world.disks[0].get("d/a.log").is_some());
    }
}

/// The second user saves a synced file that a rule matches as a new one, and does so again when the
/// server has the first half of that. Nobody deleted the file, so it must not disappear for the others.
#[test]
fn what_is_saved_as_a_new_file_twice_is_still_synced() {
    for (has_backup, seed) in with_seeds([false, true]) {
        let mut world = world(seed);
        add(&mut world, 0, &["a.log=0"]);
        sync(&mut world);
        add(&mut world, 0, &[".gitignore=*.log"]);
        sync(&mut world);
        save(&mut world, 1, "a.log=1", has_backup);
        world.devices[1].scan(&world.disks[1]).unwrap();
        while on_server(&world).contains("a.log=0") {
            world.sync_one(1).unwrap();
        }
        save(&mut world, 1, "a.log=2", false);
        sync(&mut world);
        let mut expected = paths(&[".gitignore=*.log", "a.log=2"]);
        if has_backup {
            expected.insert("a.log~=0".into());
        }
        assert_eq!(on_server(&world), expected);
        assert_eq!(on_disk(&world, 0), expected);
    }
}

/// The rules are deleted with the project, one operation at a time. The second device may see any
/// state in between, and may be killed in it. Whatever it had ignored must not count as new then.
#[test]
fn ignored_files_outlive_their_folder_and_are_not_sent() {
    for seed in 0..32 {
        let mut world = world(seed);
        let project = [
            "p/.gitignore=node_modules/\n*.log\n",
            "p/web/main.js=0",
            "p/src/x=0",
        ];
        add(&mut world, 0, &project);
        sync(&mut world);
        let ignored = ["p/node_modules/x=1", "p/web/debug.log=1", "p/.git/HEAD=1"];
        add(&mut world, 1, &ignored);
        world.catch_up(1).unwrap();

        remove(&mut world.disks[0], "p");
        world.devices[0].scan(&world.disks[0]).unwrap();
        while world.sync_one(0).unwrap() {
            world.pull(1, None).unwrap();
            if world.rng.rand_range(0..2) == 0 {
                world.sync_one(1).unwrap();
            }
            if world.rng.rand_range(0..2) == 0 {
                world.devices[1].restart(&mut world.disks[1]).unwrap();
            }
            if world.rng.rand_range(0..4) == 0 {
                world.catch_up(1).unwrap();
            }
            // Otherwise the first device would have to do without what the second one sends.
            world.pull(0, None).unwrap();
        }
        sync(&mut world);
        assert_eq!(on_server(&world), Paths::new());
        assert_eq!(on_disk(&world, 0), Paths::new());
        let mut left = paths(&["p/", "p/web/", "p/node_modules/", "p/.git/"]);
        left.extend(paths(&ignored));
        assert_eq!(on_disk(&world, 1), left);

        // A new file there is synced as anywhere else, but nothing else comes back with it.
        add(&mut world, 1, &["p/web/new=2"]);
        sync(&mut world);
        let new = paths(&["p/", "p/web/", "p/web/new=2"]);
        assert_eq!(on_server(&world), new);
        assert_eq!(on_disk(&world, 0), new);
        left.extend(new);
        assert_eq!(on_disk(&world, 1), left);
    }
}

/// After the deletion something else gets the name of the folder that had to stay.
#[test]
fn a_folder_that_was_left_makes_room() {
    let cases = [("p=file", "p (conflict)"), ("p/x=new", "p")];
    for ((new, left), seed) in with_seeds(cases) {
        for is_at_once in [false, true] {
            let mut world = world(seed);
            add(&mut world, 0, &["p/.gitignore=*.log", "p/x=0"]);
            sync(&mut world);
            add(&mut world, 1, &["p/a.log=1"]);
            world.catch_up(1).unwrap();
            remove(&mut world.disks[0], "p");
            if !is_at_once {
                sync(&mut world);
            }
            add(&mut world, 0, &[new]);
            sync(&mut world);
            let mut expected = on_disk(&world, 0);
            assert_eq!(on_server(&world), expected);
            expected.extend([format!("{left}/"), format!("{left}/a.log=1")]);
            assert_eq!(on_disk(&world, 1), expected);
        }
    }
}

/// The first user adds a file to Git that the second one has too, but ignored. That one makes room
/// as in every conflict, and is still not sent, although no rule matches its new name.
#[test]
fn an_ignored_file_makes_room_and_is_not_sent() {
    let cases: [(&str, &[&str]); 2] = [
        (".env=secret", &[".env (conflict)=secret"]),
        (
            ".env/x=secret",
            &[".env (conflict)/", ".env (conflict)/x=secret"],
        ),
    ];
    for ((theirs, left), seed) in with_seeds(cases) {
        let mut world = world(seed);
        add(&mut world, 0, &[".gitignore=.env\n"]);
        sync(&mut world);
        add(&mut world, 1, &[theirs]);
        add(&mut world, 0, &[".env=shared", ".git/index"]);
        let (id, bytes) = (FileId(1), Some(index(&[".env"])));
        world.disks[0].put(".git/index".into(), Entry { id, bytes });
        sync(&mut world);
        let mut expected = paths(&[".env=shared", ".gitignore=.env\n"]);
        assert_eq!(on_server(&world), expected);
        expected.extend(paths(left));
        assert_eq!(on_disk(&world, 1), expected);
    }
}

/// Both versions of a file that a rule matches are kept and sent. The rule matches the name of the
/// copy as well, so it must not be ignored, or it would be made again and again.
#[test]
fn a_conflict_copy_is_synced_whatever_the_rules_say() {
    for (is_deleted, seed) in with_seeds([false, true]) {
        let mut world = world(seed);
        add(&mut world, 0, &["a.log=0", "b.log=0"]);
        sync(&mut world);
        add(&mut world, 0, &[".gitignore=*.log"]);
        sync(&mut world);
        // On the second device the name of the copy is taken by an ignored file.
        add(&mut world, 1, &["a.log=second", "a (conflict).log=ignored"]);
        if is_deleted {
            world.disks[0].remove("a.log");
        } else {
            add(&mut world, 0, &["a.log=first"]);
        }
        sync(&mut world);
        let expected = if is_deleted {
            paths(&[".gitignore=*.log", "a.log=second", "b.log=0"])
        } else {
            let copy = "a (conflict 2).log=second";
            paths(&[".gitignore=*.log", "a.log=first", "b.log=0", copy])
        };
        assert_eq!(on_server(&world), expected);
        assert_eq!(on_disk(&world, 0), expected);
        assert!(world.disks[1].has(b"ignored"));
    }
}

/// The second device is about to send many files when a rule for them arrives.
#[test]
fn a_new_rule_counts_at_once() {
    const FILES: usize = 50;
    for seed in 0..8 {
        let mut world = world(seed);
        add(&mut world, 0, &[".gitignore=*.log"]);
        world.catch_up(0).unwrap();
        for file in 0..FILES {
            add(&mut world, 1, &[&format!("{file}.log=1")]);
        }
        sync(&mut world);
        assert!(on_server(&world).len() < FILES);
        assert_eq!(on_disk(&world, 1).len(), FILES + 1);
    }
}

/// A folder of both that is ignored on one device needs no space to become the same.
#[test]
fn ignored_files_make_room_on_a_full_disk() {
    let mut world = world(0);
    add(&mut world, 0, &[".gitignore=out"]);
    sync(&mut world);
    add(&mut world, 1, &["out/mine=1"]);
    add(&mut world, 0, &["out/x=0", ".git/index"]);
    let (id, bytes) = (FileId(1), Some(index(&["out/x"])));
    world.disks[0].put(".git/index".into(), Entry { id, bytes });
    world.catch_up(0).unwrap();
    world.devices[1].scan(&world.disks[1]).unwrap();
    world.pull(1, None).unwrap();
    let mut steps = 0;
    while world.step(1, Some(Fault::DiskFull)).unwrap() {
        steps += 1;
        assert!(steps < 10, "no end");
    }
    sync(&mut world);
    let expected = paths(&[".gitignore=out", "out/", "out/mine=1", "out/x=0"]);
    assert_eq!(on_disk(&world, 1), expected);
}

/// The first user deletes the rules but not the folder. What was ignored on the second device stays
/// ignored, also if the first user now has a folder with that name.
#[test]
fn a_deleted_rule_does_not_send_what_it_ignored() {
    for seed in 0..32 {
        let mut world = world(seed);
        add(&mut world, 0, &[".gitignore=out"]);
        sync(&mut world);
        add(&mut world, 1, &["out/mine=1"]);
        world.catch_up(1).unwrap();
        world.disks[0].remove(".gitignore");
        sync(&mut world);
        assert_eq!(on_server(&world), Paths::new());
        add(&mut world, 0, &["out/x=0"]);
        sync(&mut world);
        let mut expected = paths(&["out/", "out/x=0"]);
        assert_eq!(on_server(&world), expected);
        expected.extend(paths(&["out (conflict)/", "out (conflict)/mine=1"]));
        assert_eq!(on_disk(&world, 1), expected);
    }
}

/// The first user deletes a file that a rule matches, and the second one renames it. That wins, as
/// without the rule.
#[test]
fn a_rule_does_not_turn_a_move_into_a_deletion() {
    for seed in 0..32 {
        let mut world = world(seed);
        add(&mut world, 0, &["a.log=0", "b=0"]);
        sync(&mut world);
        add(&mut world, 0, &[".gitignore=*.log"]);
        sync(&mut world);
        world.disks[0].remove("a.log");
        world.disks[1].relocate("a.log", "c.log");
        if seed % 2 == 0 {
            // The deletion arrives before the next scan.
            world.catch_up(0).unwrap();
            world.pull(1, None).unwrap();
        }
        sync(&mut world);
        let expected = paths(&[".gitignore=*.log", "b=0", "c.log=0"]);
        assert_eq!(on_server(&world), expected);
        assert_eq!(on_disk(&world, 0), expected);
        assert_eq!(on_disk(&world, 1), expected);
    }
}

/// Two folders swap their names, and both are deleted while one is on its detour on the second
/// device. It has to stay there, but not with the temporary name.
#[test]
fn a_folder_that_was_left_has_its_name_back() {
    for seed in 0..32 {
        let mut world = world(seed);
        add(&mut world, 0, &[".gitignore=*.log", "a/x=0", "b/y=0"]);
        sync(&mut world);
        add(&mut world, 1, &["a/a.log=1", "b/b.log=1"]);
        world.catch_up(1).unwrap();
        world.disks[0].swap("a", "b");
        world.catch_up(0).unwrap();
        world.pull(1, None).unwrap();
        world.sync_one(1).unwrap();
        assert!(on_disk(&world, 1).iter().any(|path| path.contains(DETOUR)));
        remove(&mut world.disks[0], "a");
        remove(&mut world.disks[0], "b");
        sync(&mut world);
        let rules = ".gitignore=*.log";
        assert_eq!(on_server(&world), paths(&[rules]));
        let left = paths(&["a/", "a/a.log=1", "b/", "b/b.log=1", rules]);
        assert_eq!(on_disk(&world, 1), left);
    }
}

/// Never file by file, not even if the folder was synced under another name.
#[test]
fn a_folder_that_becomes_a_repository_is_not_sent() {
    let mut world = world(0);
    add(&mut world, 0, &["backup/HEAD=0"]);
    sync(&mut world);
    world.disks[1].relocate("backup", ".git");
    sync(&mut world);
    assert_eq!(on_server(&world), Paths::new());
    assert_eq!(on_disk(&world, 1), paths(&[".git/", ".git/HEAD=0"]));
}

/// The first user changes the rules, so that none leaves out what is ignored on the second device. That
/// is for the second user to decide, but what is new there follows the new rules.
#[test]
fn rules_of_others_do_not_send_what_was_ignored() {
    let cases = [
        &[".laguneignore=!.env\n!out"][..],
        &[".cloudignore=!.env\n!out"],
        &[".gitignore=other"],
        &[".gitignore=.env\nout\n!.env\n!out"],
        &[".gitignore=out", ".cloudignore=.env", ".laguneignore=!*"],
    ];
    for (rules, seed) in with_seeds(cases) {
        let mut world = world(seed);
        add(&mut world, 0, &[ENV_RULES]);
        sync(&mut world);
        add(&mut world, 1, &[".env=secret", "out/x=hidden"]);
        world.catch_up(1).unwrap();
        add(&mut world, 0, rules);
        sync(&mut world);
        add(&mut world, 1, &["p/.env=later"]);
        sync(&mut world);
        assert!(world.kept.contains(&b"later"[..]), "{rules:?}");
        assert!(!world.kept.contains(&b"secret"[..]), "{rules:?}");

        world.disks[1].relocate(".env", "mine");
        sync(&mut world);
        assert!(on_server(&world).contains("mine=secret"), "{rules:?}");
        assert!(!world.kept.contains(&b"hidden"[..]), "{rules:?}");
    }
}

/// Two folders are ignored on the second device. Others change the rules and sync a file in each of them.
/// Both become the same as the new ones, and what else is in them stays here. It does not matter that another
/// file has to make room, or that both users have edited one.
#[test]
fn ignored_folders_keep_their_names_when_others_sync_something_in_them() {
    for (rules, seed) in with_seeds(["log\ntmp\nother", "log/*\ntmp/*\n!.keep"]) {
        let mut world = world(seed);
        add(&mut world, 0, &[".gitignore=log\ntmp", "both=0"]);
        sync(&mut world);
        add(&mut world, 1, &["log/x=1", "tmp/x=2"]);
        world.catch_up(1).unwrap();
        add(&mut world, 1, &["both=3", "new=4"]);
        let rules = format!(".gitignore={rules}");
        let mut new = vec![&*rules, "log/", "log/.keep=", "tmp/", "tmp/.keep="];
        new.extend(["both=5", "new=6"]);
        add(&mut world, 0, &new);
        add(&mut world, 0, &[".git/"]);
        let (id, bytes) = (FileId(1), Some(index(&["log/.keep", "tmp/.keep"])));
        world.disks[0].put(".git/index".into(), Entry { id, bytes });
        sync(&mut world);
        let mut expected = paths(&new);
        expected.extend(paths(&["both (conflict)=3", "new (conflict)=4"]));
        assert_eq!(on_server(&world), expected, "seed {seed}");
        expected.extend(paths(&["log/x=1", "tmp/x=2"]));
        assert_eq!(on_disk(&world, 1), expected, "seed {seed}");
    }
}

/// Its user deletes an ignored file after the scan that saw it, while others take the rules away. A new one
/// in its place stays ignored, and the simulator must not call that a mistake.
#[test]
fn what_takes_the_place_of_a_file_deleted_after_the_scan_may_stay_ignored() {
    for seed in 0..32 {
        let mut world = world(seed);
        add(&mut world, 0, &[".gitignore=.env"]);
        sync(&mut world);
        add(&mut world, 1, &[".env=1"]);
        world.catch_up(1).unwrap();
        world.disks[0].remove(".gitignore");
        world.catch_up(0).unwrap();
        world.devices[1].scan(&world.disks[1]).unwrap();
        world.pull(1, None).unwrap();
        world.disks[1].remove(".env");
        while world.sync_one(1).unwrap() {}
        add(&mut world, 1, &[".env=2"]);
        sync(&mut world);
        assert!(!world.kept.contains(&b"2"[..]), "seed {seed}");
        world.users.contradicted = true;
        assert_eq!(world.settle(), Ok(()), "seed {seed}");
    }
}

/// The first user takes the rules away, and nothing is sent. Then the second one adds it to a repository,
/// although a rule for something else did not change anything.
#[test]
fn what_its_user_tracks_after_the_rules_are_gone_is_sent() {
    for seed in 0..32 {
        let mut world = world(seed);
        add(&mut world, 0, &[".gitignore=.env"]);
        sync(&mut world);
        add(&mut world, 1, &[".env=1", ".git/"]);
        world.catch_up(1).unwrap();
        world.disks[0].remove(".gitignore");
        sync(&mut world);
        add(&mut world, 1, &[".gitignore=dist"]);
        sync(&mut world);
        assert!(!world.kept.contains(&b"1"[..]), "seed {seed}");
        let (id, bytes) = (FileId(1), Some(index(&[".env"])));
        world.disks[1].put(".git/index".into(), Entry { id, bytes });
        sync(&mut world);
        assert!(on_server(&world).contains(".env=1"), "seed {seed}");
    }
}

/// This engine lets the rules decide, whoever changed them.
#[test]
fn catches_an_engine_that_sends_what_others_allow() {
    let engine = Engine {
        keep_ignored: |_, _, _, _, _| {},
        ..Engine::default()
    };
    for rules in [".laguneignore=!.env", ".gitignore=other"] {
        let mut world = World::new(engine, 2, Rand64::new(0));
        add(&mut world, 0, &[".gitignore=.env"]);
        sync(&mut world);
        add(&mut world, 1, &[".env=secret"]);
        world.catch_up(1).unwrap();
        add(&mut world, 0, &[rules]);
        world.catch_up(0).unwrap();
        let failure = world.catch_up(1).unwrap_err();
        assert!(failure.contains("which is ignored"), "{failure}");
    }
}

/// Programs often save a file as a new one, and others get that as a deletion and a new file. A scan
/// between the two finds no rules.
#[test]
fn replaced_rules_send_nothing_until_the_user_there_changes_them() {
    for (is_still_ignored, seed) in with_seeds([false, true]) {
        let mut world = world(seed);
        add(&mut world, 0, &[".gitignore=*.log"]);
        sync(&mut world);
        add(&mut world, 1, &["a.log=1"]);
        world.catch_up(1).unwrap();
        world.disks[0].remove(".gitignore");
        let rules = if is_still_ignored {
            "*.log\n*.tmp"
        } else {
            "*.tmp"
        };
        add(&mut world, 0, &[&format!(".gitignore={rules}")]);
        catch_up(&mut world, 0);
        catch_up(&mut world, 1);
        sync(&mut world);
        assert!(!world.disks[0].has(b"1") && world.disks[1].has(b"1"));
        add(&mut world, 1, &[".gitignore=!*.log"]);
        sync(&mut world);
        assert!(world.disks[0].has(b"1"));
    }
}

/// The first user saves the rules as a new file, and both versions match `.env`. The second user
/// creates it as soon as the old rules are no longer on the server. Nobody can take back what is sent
/// then, so the new ones have to be there already.
#[test]
fn a_new_file_is_not_sent_between_the_old_and_the_new_rules() {
    for (has_backup, seed) in with_seeds([false, true]) {
        let mut world = world(seed);
        add(&mut world, 0, &[".gitignore=.env"]);
        sync(&mut world);
        save(&mut world, 0, ".gitignore=.env\n*.log", has_backup);
        world.devices[0].scan(&world.disks[0]).unwrap();
        while on_server(&world).contains(".gitignore=.env") {
            world.sync_one(0).unwrap();
        }
        world.catch_up(1).unwrap();
        add(&mut world, 1, &[".env=secret"]);
        world.catch_up(1).unwrap();
        sync(&mut world);
        assert!(!world.kept.contains(&b"secret"[..]));
    }
}

/// Like `replaced_rules_send_nothing_until_the_user_there_changes_them`, but the new rules come late. If
/// they are about something else, it does not matter who wrote them.
#[test]
fn replaced_rules_send_nothing_also_if_they_come_late() {
    type Replace = fn(&mut World);
    let cases: [(&str, Replace); 4] = [
        (
            "the second device is stopped, and they are replaced again",
            |world| {
                save(world, 0, ".gitignore=*.tmp", false);
                world.catch_up(0).unwrap();
                world.pull(1, None).unwrap();
                while world.disks[1].get(".gitignore").is_some() {
                    world.sync_one(1).unwrap();
                }
                save(world, 0, ".gitignore=*.tmp\n*.bak", false);
            },
        ),
        ("the first user writes them later", |world| {
            world.disks[0].remove(".gitignore");
            sync(world);
            add(world, 0, &[".gitignore=*.tmp"]);
        }),
        ("the second user writes them later", |world| {
            world.disks[0].remove(".gitignore");
            sync(world);
            add(world, 1, &[".gitignore=*.tmp"]);
        }),
        ("some that match it come first", |world| {
            world.disks[0].remove(".gitignore");
            sync(world);
            add(world, 0, &[".gitignore=a.*"]);
            sync(world);
            assert!(!on_server(world).contains("a.log=1"));
            save(world, 0, ".gitignore=*.tmp", true);
        }),
    ];
    for (case, seed) in with_seeds([0_usize, 1, 2, 3]) {
        let mut world = world(seed);
        add(&mut world, 0, &[".gitignore=*.log"]);
        sync(&mut world);
        add(&mut world, 1, &["a.log=1"]);
        world.catch_up(1).unwrap();
        let (name, replace) = cases[case];
        replace(&mut world);
        catch_up(&mut world, 0);
        catch_up(&mut world, 1);
        sync(&mut world);
        assert!(!world.disks[0].has(b"1"), "{name}, seed {seed}");
        add(&mut world, 1, &[".gitignore=!*.log"]);
        sync(&mut world);
        assert!(world.disks[0].has(b"1"), "{name}, seed {seed}");
    }
}

/// On the second device `.env` made room, and then some rules are replaced that have nothing to do
/// with its new name.
#[test]
fn what_made_room_stays_ignored_when_rules_are_replaced() {
    for seed in 0..32 {
        let mut world = world(seed);
        add(&mut world, 0, &[".gitignore=.env"]);
        sync(&mut world);
        add(&mut world, 1, &[".env=secret"]);
        add(&mut world, 0, &[".env=shared", ".git/index"]);
        let (id, bytes) = (FileId(1), Some(index(&[".env"])));
        world.disks[0].put(".git/index".into(), Entry { id, bytes });
        sync(&mut world);
        world.disks[0].remove(".gitignore");
        add(&mut world, 0, &[".gitignore=*.tmp"]);
        sync(&mut world);
        assert!(!world.disks[0].has(b"secret") && world.disks[1].has(b"secret"));

        // Its user chooses another name, so that is no longer the reason.
        world.disks[1].relocate(".env (conflict)", "notes");
        sync(&mut world);
        assert!(world.disks[0].has(b"secret"));
    }
}

/// The file with the rules has to make room for a folder of others. Then no rule is left on the second
/// device, but its user did not do that.
#[test]
fn rules_that_make_room_send_nothing() {
    let cases = [".gitignore", ".cloudignore", ".laguneignore"];
    for (name, seed) in with_seeds(cases) {
        let mut world = world(seed);
        add(&mut world, 0, &[&format!("{name}/x=1")]);
        add(&mut world, 1, &[&format!("{name}=.env"), ".env=secret"]);
        sync(&mut world);
        let made_room = format!("{name} (conflict)=.env");
        let mut expected = paths(&[&format!("{name}/"), &format!("{name}/x=1"), &made_room]);
        assert_eq!(on_server(&world), expected);
        expected.insert(".env=secret".into());
        assert_eq!(on_disk(&world, 1), expected);
    }
}

/// The same, but the device cannot rename the file with the rules yet. What others write into it still gets
/// there.
#[test]
fn rules_that_cannot_make_room_send_nothing() {
    let mut world = world(0);
    add(&mut world, 0, &["rules=.env"]);
    sync(&mut world);
    world.disks[1].relocate("rules", ".gitignore");
    add(&mut world, 1, &[".env=secret"]);
    add(&mut world, 0, &["rules=other", ".gitignore/"]);
    world.catch_up(0).unwrap();
    world.devices[1].scan(&world.disks[1]).unwrap();
    world.pull(1, None).unwrap();
    let mut steps = 0;
    while world.step(1, Some(Fault::NamesFail)).unwrap() {
        steps += 1;
        assert!(steps < 10, "no end");
    }
    assert!(on_disk(&world, 1).contains(".gitignore=other"));
    sync(&mut world);
    let mut expected = paths(&[".gitignore/", ".gitignore (conflict)=other"]);
    assert_eq!(on_server(&world), expected);
    expected.insert(".env=secret".into());
    assert_eq!(on_disk(&world, 1), expected);
}

/// Others swap a file with rules with another one, and swap them back while the first one still has the name
/// of a detour here. Its user has made other rules in that place meanwhile, which have to make room.
#[test]
fn rules_that_make_room_for_some_on_a_detour_send_nothing() {
    let mut detours = 0;
    for seed in 0..32 {
        let mut world = world(seed);
        add(&mut world, 0, &[".gitignore=old", "x=new"]);
        sync(&mut world);
        let swap = |world: &mut World| {
            for (old, new) in [(".gitignore", "y"), ("x", ".gitignore"), ("y", "x")] {
                world.disks[0].relocate(old, new);
            }
            world.catch_up(0).unwrap();
        };
        swap(&mut world);
        world.devices[1].scan(&world.disks[1]).unwrap();
        world.pull(1, None).unwrap();
        world.sync_one(1).unwrap();
        if world.disks[1].get(".gitignore").is_some() {
            continue;
        }
        detours += 1;
        swap(&mut world);
        add(&mut world, 1, &[".gitignore=.env", ".env=secret"]);
        sync(&mut world);
        assert!(!world.kept.contains(&b"secret"[..]), "seed {seed}");
        assert!(world.disks[1].has(b"secret"), "seed {seed}");
    }
    assert!(detours > 0);
}

/// Others change the rules, and then a folder takes the place of an ignored file, or the other way round.
/// Some rules only match folders, but nobody here has changed them.
#[test]
fn what_others_say_about_folders_does_not_send_what_takes_the_place_of_a_file() {
    let cases = [
        (".env=old", ".gitignore=!.env/", ".env/x=secret"),
        (".env/x=old", ".gitignore=.env/\n!.env/", ".env=secret"),
    ];
    for ((old, rules, new), seed) in with_seeds(cases) {
        let mut world = world(seed);
        add(&mut world, 0, &[".gitignore=.env"]);
        sync(&mut world);
        add(&mut world, 1, &[old]);
        world.catch_up(1).unwrap();
        add(&mut world, 0, &[rules]);
        sync(&mut world);
        remove(&mut world.disks[1], ".env");
        add(&mut world, 1, &[new]);
        sync(&mut world);
        assert!(!world.kept.contains(&b"secret"[..]), "{new}");

        add(&mut world, 1, &[&format!("{rules}\n!.env")]);
        sync(&mut world);
        assert!(world.kept.contains(&b"secret"[..]), "{new}");
        assert!(!world.kept.contains(&b"old"[..]), "{new}");
    }
}

/// Others take the rule away, so `.env` stays ignored without one. Its user makes a folder of it, or the
/// other way round, and says something about it before the next sync. That counts for what is there now.
#[test]
fn what_its_user_allows_is_sent_also_if_its_kind_changed() {
    let (folder, file) = ((".env=old", ".env/x"), (".env/x=old", ".env"));
    let cases = [
        (folder, Some("!.env/"), true),
        (folder, None, true),
        (file, Some("!.env"), true),
        (file, Some("!.env/"), false),
    ];
    for (((old, new), rule, is_allowed), seed) in with_seeds(cases) {
        let mut world = world(seed);
        add(&mut world, 0, &[".gitignore=.env"]);
        sync(&mut world);
        add(&mut world, 1, &[old, ".git/"]);
        world.catch_up(1).unwrap();
        add(&mut world, 0, &[".gitignore=other"]);
        sync(&mut world);
        remove(&mut world.disks[1], ".env");
        add(&mut world, 1, &[&format!("{new}=new")]);
        if let Some(rule) = rule {
            add(&mut world, 1, &[&format!(".laguneignore={rule}")]);
        } else {
            let (id, bytes) = (FileId(1), Some(index(&[new])));
            world.disks[1].put(".git/index".into(), Entry { id, bytes });
        }
        sync(&mut world);
        let is_sent = world.kept.contains(&b"new"[..]);
        assert_eq!(is_sent, is_allowed, "{new}, {rule:?}, seed {seed}");
        assert!(!world.kept.contains(&b"old"[..]));
    }
}

/// The first user replaces the rules, but deletes the new ones before the second device has them. Then
/// the rules in the folder are replaced. These are there again, but the others are still missing.
#[test]
fn replaced_rules_do_not_make_up_for_others_that_are_missing() {
    for seed in 0..32 {
        let mut world = world(seed);
        add(&mut world, 0, &[".gitignore=mine", "p/.gitignore=other"]);
        sync(&mut world);
        add(&mut world, 1, &["p/mine=1"]);
        world.catch_up(1).unwrap();
        world.disks[0].remove(".gitignore");
        add(&mut world, 0, &[".gitignore=mine"]);
        world.catch_up(0).unwrap();
        world.pull(1, None).unwrap();
        while world.disks[1].get(".gitignore").is_some() {
            world.sync_one(1).unwrap();
        }
        for path in [".gitignore", "p/.gitignore"] {
            world.disks[0].remove(path);
        }
        add(&mut world, 0, &["p/.gitignore=new"]);
        sync(&mut world);
        let mut expected = paths(&["p/", "p/.gitignore=new"]);
        assert_eq!(on_server(&world), expected);
        expected.insert("p/mine=1".into());
        assert_eq!(on_disk(&world, 1), expected);
    }
}

/// The first user deletes the rules, and the second one edits them at the same time. That wins, so
/// what the second one has must follow the new rules.
#[test]
fn edited_rules_win_against_their_deletion() {
    for seed in 0..32 {
        let mut world = world(seed);
        add(&mut world, 0, &[".gitignore=*.log"]);
        sync(&mut world);
        add(&mut world, 1, &["a.log=1"]);
        world.catch_up(1).unwrap();
        world.disks[0].remove(".gitignore");
        world.catch_up(0).unwrap();
        // The deletion is planned already.
        world.pull(1, None).unwrap();
        world.devices[1].restart(&mut world.disks[1]).unwrap();
        add(&mut world, 1, &[".gitignore=*.tmp"]);
        catch_up(&mut world, 1);
        sync(&mut world);
        assert_eq!(on_disk(&world, 0), paths(&[".gitignore=*.tmp", "a.log=1"]));
    }
}

/// Both deleted folders have to stay on the second device, and both are in the way. The first one
/// becomes the same as the new folder, and that takes a new scan before the second one is renamed.
#[test]
fn a_folder_that_was_left_does_not_come_back_with_a_new_name() {
    for seed in 0..32 {
        let mut world = world(seed);
        add(&mut world, 0, &[".gitignore=*.log", "a/x=0", "b/x=0"]);
        sync(&mut world);
        add(&mut world, 1, &["a/a.log=1", "b/b.log=1"]);
        world.catch_up(1).unwrap();
        remove(&mut world.disks[0], "a");
        remove(&mut world.disks[0], "b");
        let new = [".gitignore=*.log", "a/new=0", "b=file"];
        add(&mut world, 0, &new);
        sync(&mut world);
        let mut expected = paths(&new);
        expected.insert("a/".into());
        assert_eq!(on_server(&world), expected);
        assert!(world.disks[1].get("b (conflict)/b.log").is_some());
    }
}

/// The first user moves a file to where it is ignored, and the second one edits it at the same time.
/// It comes back, and the old one is a file of its own from then on.
#[test]
fn a_file_can_be_ignored_and_come_back() {
    for (place, seed) in with_seeds([".git", "out/a"]) {
        let mut world = world(seed);
        add(&mut world, 0, &[".gitignore=out", "a=0"]);
        sync(&mut world);
        add(&mut world, 0, &["out/"]);
        world.disks[0].relocate("a", place);
        add(&mut world, 1, &["a=edited"]);
        sync(&mut world);
        assert!(world.disks[0].has(b"0") && world.disks[0].has(b"edited"));
        assert_eq!(on_server(&world), paths(&[".gitignore=out", "a=edited"]));
        world.disks[0].relocate(place, "b");
        sync(&mut world);
        let expected = paths(&[".gitignore=out", "a=edited", "b=0"]);
        assert_eq!(on_server(&world), expected);
    }
}

/// The server has the file, but the answer comes after the new rule for it. Others may use it.
#[test]
fn a_new_rule_does_not_delete_what_was_just_sent() {
    let mut world = world(0);
    add(&mut world, 0, &["a.log=0"]);
    world.devices[0].scan(&world.disks[0]).unwrap();
    world.step(0, Some(Fault::AnswerLost)).unwrap();
    world.catch_up(1).unwrap();
    add(&mut world, 0, &[".gitignore=*.log"]);
    sync(&mut world);
    let expected = paths(&[".gitignore=*.log", "a.log=0"]);
    assert_eq!(on_server(&world), expected);
    assert_eq!(on_disk(&world, 1), expected);
}

/// The first user deletes the build folder, which stays on the second device because of what is
/// ignored in it. The next build there replaces it, and nobody else has or wants that one, also if
/// the rule for the whole folder comes only when it is about to be sent.
#[test]
fn a_new_folder_in_place_of_one_that_was_left_is_not_sent() {
    let new_rules = ".gitignore=out";
    for (rules, seed) in with_seeds([new_rules, ".gitignore=mine"]) {
        let mut world = world(seed);
        add(&mut world, 0, &["out/x=0"]);
        sync(&mut world);
        add(&mut world, 0, &[rules]);
        sync(&mut world);
        add(&mut world, 1, &["out/mine=1"]);
        world.catch_up(1).unwrap();
        remove(&mut world.disks[0], "out");
        sync(&mut world);
        assert_eq!(on_disk(&world, 1), paths(&[rules, "out/", "out/mine=1"]));
        remove(&mut world.disks[1], "out");
        add(&mut world, 1, &["out/mine=2"]);
        if rules != new_rules {
            world.devices[1].restart(&mut world.disks[1]).unwrap();
            add(&mut world, 1, &[new_rules]);
        }
        sync(&mut world);
        assert_eq!(on_server(&world), paths(&[new_rules]));
        assert!(world.disks[1].has(b"2"));
    }
}

/// The second user moves a conflict copy to where it is ignored. The next conflict with the same
/// content makes a copy with the same id, and that one has to be sent.
#[test]
fn a_conflict_copy_is_sent_again_after_the_first_one_was_ignored() {
    for (rules, seed) in with_seeds([".gitignore=", ".gitignore=*.log"]) {
        let mut world = world(seed);
        add(&mut world, 0, &["a.log=0"]);
        sync(&mut world);
        // It matches the copy as well, but a conflict keeps that.
        add(&mut world, 0, &[rules]);
        sync(&mut world);
        for first in ["1", "2"] {
            let file = format!("a.log={first}");
            add(&mut world, 0, &[&file]);
            world.catch_up(0).unwrap();
            add(&mut world, 1, &["a.log=mine", ".git/"]);
            if seed % 2 == 0 {
                // It learns about the conflict only when it sends its own version.
                world.devices[1].scan(&world.disks[1]).unwrap();
                while world.sync_one(1).unwrap() {}
            }
            sync(&mut world);
            let expected = paths(&[&file, "a (conflict).log=mine", rules]);
            assert_eq!(on_server(&world), expected);
            world.disks[1].relocate("a (conflict).log", &format!(".git/{first}"));
            sync(&mut world);
        }
    }
}

/// Two users move a file that a third one deletes, so both bring it back. The first one wins, but
/// nothing was ever synced where the second one had it. What its user puts there is something new.
#[test]
fn what_takes_a_place_that_was_never_synced_is_not_sent() {
    for seed in 0..32 {
        let mut world = World::new(Engine::default(), 3, Rand64::new(seed));
        add(&mut world, 0, &[".gitignore=.env", "x=0"]);
        for device in 0..3 {
            catch_up(&mut world, device);
        }
        world.disks[0].remove("x");
        world.disks[1].relocate("x", "first");
        world.disks[2].relocate("x", ".env");
        for device in 0..2 {
            world.catch_up(device).unwrap();
            // It plans, but its user is faster.
            world.pull(2, None).unwrap();
            world.devices[2].restart(&mut world.disks[2]).unwrap();
        }
        world.disks[2].relocate(".env", "second");
        add(&mut world, 2, &[".env=secret"]);
        for device in [2, 0, 1, 2] {
            catch_up(&mut world, device);
        }
        assert!(!world.disks[0].has(b"secret") && world.disks[2].has(b"secret"));
    }
}

/// The same for a folder whose move was undone, because the first user moved the other one into it.
#[test]
fn what_takes_the_place_of_an_undone_move_is_not_sent() {
    for seed in 0..32 {
        let mut world = world(seed);
        add(&mut world, 0, &["a/.gitignore=b", "b/x=0"]);
        sync(&mut world);
        world.disks[0].relocate("a", "b/a");
        world.disks[1].relocate("b", "a/b");
        world.catch_up(0).unwrap();
        world.pull(1, None).unwrap();
        world.devices[1].restart(&mut world.disks[1]).unwrap();
        world.disks[1].relocate("a/b", "b");
        add(&mut world, 1, &["a/b/mine=1"]);
        sync(&mut world);
        let expected = paths(&["b/", "b/a/", "b/a/.gitignore=b", "b/x=0"]);
        assert_eq!(on_server(&world), expected);
        assert!(world.disks[1].has(b"1"));
    }
}

/// On the second device `.env` made room, so it stays ignored without a rule. Its user moves it away
/// and later back. That is a choice, and nobody would see why the file is not synced.
#[test]
fn what_made_room_follows_the_rules_after_its_user_moved_it() {
    for seed in 0..32 {
        let mut world = world(seed);
        add(&mut world, 0, &[".gitignore=.env\nout"]);
        sync(&mut world);
        add(&mut world, 1, &[".env=mine"]);
        add(&mut world, 0, &[".env=shared", ".git/index"]);
        let (id, bytes) = (FileId(1), Some(index(&[".env"])));
        world.disks[0].put(".git/index".into(), Entry { id, bytes });
        sync(&mut world);
        world.disks[1].relocate(".env (conflict)", "out");
        sync(&mut world);
        assert!(!world.disks[0].has(b"mine"));
        world.disks[1].relocate("out", ".env (conflict)");
        sync(&mut world);
        assert!(world.disks[0].has(b"mine"));
    }
}

/// `.env` stays ignored without a rule on the second device, and has to make room. The device is
/// killed after it noted the new name, but before the file has it.
#[test]
fn what_is_about_to_make_room_is_not_sent() {
    for seed in 0..32 {
        let mut world = world(seed);
        add(&mut world, 0, &[".gitignore=.env"]);
        sync(&mut world);
        add(&mut world, 1, &[".env=secret"]);
        world.catch_up(1).unwrap();
        world.disks[0].remove(".gitignore");
        sync(&mut world);
        assert_eq!(on_server(&world), Paths::new());
        add(&mut world, 0, &[".env=shared"]);
        world.catch_up(0).unwrap();
        world.pull(1, None).unwrap();
        for _ in 0..2 {
            world.devices[1].restart(&mut world.disks[1]).unwrap();
        }
        sync(&mut world);
        assert_eq!(on_server(&world), paths(&[".env=shared"]));
        let left = paths(&[".env=shared", ".env (conflict)=secret"]);
        assert_eq!(on_disk(&world, 1), left);
    }
}

/// The first user renames the file with the rules and later renames it back. Only the name in between
/// applied in the repository of the second user, so those rules are lost and not back.
#[test]
fn rules_that_are_back_in_an_earlier_place_are_not_all_back() {
    for seed in 0..32 {
        let mut world = world(seed);
        add(&mut world, 0, &[".gitignore=out", "p/x=0"]);
        sync(&mut world);
        add(&mut world, 1, &["p/out=mine"]);
        world.catch_up(1).unwrap();
        world.disks[0].relocate(".gitignore", ".cloudignore");
        sync(&mut world);
        add(&mut world, 1, &["p/.git/"]);
        world.disks[0].relocate(".cloudignore", ".gitignore");
        sync(&mut world);
        assert!(!world.disks[0].has(b"mine") && world.disks[1].has(b"mine"));
    }
}

/// The folder that was left becomes the same as a new one. Before the device syncs again, the first
/// user deletes that one too, and it must not look new on the second device.
#[test]
fn a_folder_that_became_a_new_one_can_be_deleted_at_once() {
    for seed in 0..32 {
        let mut world = world(seed);
        add(&mut world, 0, &[".gitignore=*.log", "p/x=0"]);
        sync(&mut world);
        add(&mut world, 1, &["p/a.log=1"]);
        world.catch_up(1).unwrap();
        remove(&mut world.disks[0], "p");
        sync(&mut world);
        add(&mut world, 0, &["p/"]);
        world.catch_up(0).unwrap();
        world.devices[1].scan(&world.disks[1]).unwrap();
        world.pull(1, None).unwrap();
        world.sync_one(1).unwrap();
        let id = |world: &World, device: usize| world.disks[device].get("p").unwrap().id;
        assert_eq!(id(&world, 0), id(&world, 1));
        world.disks[0].remove("p");
        world.catch_up(0).unwrap();
        sync(&mut world);
        let mut expected = paths(&[".gitignore=*.log"]);
        assert_eq!(on_server(&world), expected);
        expected.extend(paths(&["p/", "p/a.log=1"]));
        assert_eq!(on_disk(&world, 1), expected);
    }
}

/// The first user moves a synced file to where it is ignored and, when the others have deleted it, on
/// to `.env`. The second one had edited it meanwhile, so it comes back with its id. The `.env` is
/// something else by then, also if a third user deleted the rule for it, or if it is where the file
/// comes back.
#[test]
fn an_ignored_file_is_not_sent_when_its_id_comes_back() {
    let cases = [("a", false), ("a", true), (".env", false), (".env", true)];
    for ((path, is_rule_deleted), seed) in with_seeds(cases) {
        let mut world = World::new(Engine::default(), 3, Rand64::new(seed));
        let all = |world: &mut World| {
            for device in [0, 1, 2, 0, 1, 2] {
                catch_up(world, device);
            }
        };
        add(&mut world, 0, &[&format!("{path}=0")]);
        all(&mut world);
        let rules = ".gitignore=.env\nout";
        add(&mut world, 0, &[rules, "out/"]);
        all(&mut world);
        world.disks[0].relocate(path, "out/a");
        catch_up(&mut world, 0);
        world.disks[0].relocate("out/a", ".env");
        add(&mut world, 0, &[".env=secret"]);
        if is_rule_deleted {
            world.disks[2].remove(".gitignore");
            catch_up(&mut world, 2);
            catch_up(&mut world, 0);
        }
        add(&mut world, 1, &[&format!("{path}=edited")]);
        catch_up(&mut world, 1);
        all(&mut world);

        let mut expected = paths(&[&format!("{path}=edited")]);
        if !is_rule_deleted {
            expected.insert(rules.into());
        }
        assert_eq!(on_server(&world), expected);
        assert_eq!(on_disk(&world, 1), expected);
        assert_eq!(on_disk(&world, 2), expected);
        let made_room = path == ".env";
        let left = if made_room { ".env (conflict)" } else { ".env" };
        expected.extend(["out/".into(), format!("{left}=secret")]);
        assert_eq!(on_disk(&world, 0), expected);
        assert!(!world.kept.contains(&b"secret"[..]));
    }
}

/// The same if no rule here forbids where it is now, but new ones of another user do. They come together
/// with its id. The user can also move it on after the device has looked.
#[test]
fn what_was_out_of_the_sync_follows_the_rules_of_others_when_its_id_comes_back() {
    for (is_late, seed) in with_seeds([false, true]) {
        let mut world = world(seed);
        add(&mut world, 0, &[".gitignore=out", "web/x=0", "a=0"]);
        sync(&mut world);
        add(&mut world, 0, &["out/"]);
        world.disks[0].relocate("a", "out/a");
        catch_up(&mut world, 0);
        add(&mut world, 1, &["a=edited", "web/.gitignore=.env"]);
        catch_up(&mut world, 1);
        if is_late {
            world.devices[0].scan(&world.disks[0]).unwrap();
        }
        world.disks[0].relocate("out/a", "web/.env");
        add(&mut world, 0, &["web/.env=secret"]);
        if is_late {
            world.pull(0, None).unwrap();
        }
        sync(&mut world);
        let rules = [".gitignore=out", "web/.gitignore=.env"];
        let mut expected = paths(&["web/", "web/x=0", "a=edited"]);
        expected.extend(paths(&rules));
        assert_eq!(on_server(&world), expected, "seed {seed}");
        assert_eq!(on_disk(&world, 1), expected, "seed {seed}");
        expected.extend(paths(&["out/", "web/.env=secret"]));
        assert_eq!(on_disk(&world, 0), expected, "seed {seed}");
        assert!(!world.kept.contains(&b"secret"[..]), "seed {seed}");
    }
}

/// Two devices make the same conflict copy. Before the second one sends it, its user moves it to
/// `.env`, and then the other one is sent. So it gets a new id. If somebody else has deleted the rule for it by
/// then, it still stays ignored until its own user allows it.
#[test]
fn a_conflict_copy_that_is_ignored_is_not_sent_when_another_device_has_it_too() {
    let mut deleted = 0;
    for (is_rule_deleted, seed) in with_seeds([false, true]) {
        let mut world = World::new(Engine::default(), 3, Rand64::new(seed));
        add(&mut world, 0, &[".gitignore=.env", "a=0"]);
        for device in 0..3 {
            world.catch_up(device).unwrap();
        }
        add(&mut world, 0, &["a=first"]);
        world.catch_up(0).unwrap();
        for device in [1, 2] {
            add(&mut world, device, &["a=mine"]);
            world.devices[device].scan(&world.disks[device]).unwrap();
            world.pull(device, None).unwrap();
            world.sync_one(device).unwrap();
        }
        if is_rule_deleted {
            // Otherwise it would make the copy again.
            world.sync_one(1).unwrap();
            if !world.disks[1].has(b"first") {
                continue;
            }
            assert!(!on_server(&world).contains("a (conflict)=mine"));
            deleted += 1;
        }
        world.disks[1].relocate("a (conflict)", ".env");
        add(&mut world, 1, &[".env=secret"]);
        if is_rule_deleted {
            world.disks[0].remove(".gitignore");
            for device in [0, 1, 1] {
                catch_up(&mut world, device);
            }
        }
        let id = |world: &World| world.disks[1].get(".env").unwrap().id;
        let old_id = id(&world);
        for device in [2, 1, 0, 2, 1] {
            catch_up(&mut world, device);
        }
        assert_ne!(id(&world), old_id);
        let mut expected = paths(&["a=first", "a (conflict)=mine"]);
        if !is_rule_deleted {
            expected.insert(".gitignore=.env".into());
        }
        assert_eq!(on_server(&world), expected);
        expected.insert(".env=secret".into());
        assert_eq!(on_disk(&world, 1), expected);
        assert!(!world.kept.contains(&b"secret"[..]));

        add(&mut world, 1, &[".gitignore=!.env"]);
        catch_up(&mut world, 1);
        assert!(on_server(&world).contains(".env=secret"));
    }
    assert!(deleted > 0);
}

/// The user moves a synced file to where it is ignored, and the answer to its deletion is lost. The
/// file is at `.env` already when the device learns that the server did it.
#[test]
fn an_ignored_file_is_not_sent_when_its_deletion_is_confirmed_late() {
    for seed in 0..32 {
        let mut world = world(seed);
        add(&mut world, 0, &[".gitignore=.env\nout", "a=0", "out/"]);
        sync(&mut world);
        world.disks[0].relocate("a", "out/a");
        world.devices[0].scan(&world.disks[0]).unwrap();
        world.step(0, Some(Fault::AnswerLost)).unwrap();
        world.disks[0].relocate("out/a", ".env");
        add(&mut world, 0, &[".env=secret"]);
        sync(&mut world);
        assert_eq!(on_server(&world), paths(&[".gitignore=.env\nout"]));
        assert!(world.disks[0].has(b"secret"));
    }
}

pub const ENV_RULES: &str = ".gitignore=.env\nout";

/// `.env` is synced although a rule matches it, because a conflict kept the version of the second user
/// or a program saved it as a new file.
fn world_with_env(engine: Engine, is_conflict: bool, seed: u128) -> World {
    let mut world = World::new(engine, 2, Rand64::new(seed));
    add(&mut world, 0, &[".env=0"]);
    sync(&mut world);
    add(&mut world, 0, &[ENV_RULES]);
    sync(&mut world);
    if is_conflict {
        world.disks[0].remove(".env");
        catch_up(&mut world, 0);
    } else {
        world.disks[1].remove(".env");
    }
    add(&mut world, 1, &[".env=kept", "out/"]);
    sync(&mut world);
    assert_eq!(on_server(&world), paths(&[ENV_RULES, ".env=kept"]));
    world
}

/// The second user moves it to where it is ignored, so the others delete it, and back. Now the rules
/// decide about it, also if the answer to the deletion is lost, or if the other user has deleted it
/// too.
#[test]
fn what_was_kept_against_a_rule_is_not_sent_after_it_was_ignored() {
    #[derive(Clone, Copy, PartialEq)]
    enum End {
        Confirmed,
        AnswerLost,
        DeletedByBoth,
    }
    let ends = [End::Confirmed, End::AnswerLost, End::DeletedByBoth];
    let cases: [_; 6] = std::array::from_fn(|case| (case < 3, ends[case % 3]));
    for ((is_conflict, end), seed) in with_seeds(cases) {
        let mut world = world_with_env(Engine::default(), is_conflict, seed);
        world.disks[1].relocate(".env", "out/x");
        match end {
            End::Confirmed => sync(&mut world),
            End::AnswerLost => {
                world.devices[1].scan(&world.disks[1]).unwrap();
                world.step(1, Some(Fault::AnswerLost)).unwrap();
            }
            End::DeletedByBoth => {
                world.disks[0].remove(".env");
                catch_up(&mut world, 0);
                catch_up(&mut world, 1);
            }
        }
        world.disks[1].relocate("out/x", ".env");
        add(&mut world, 1, &[".env=secret"]);
        sync(&mut world);
        let mut expected = paths(&[ENV_RULES]);
        assert_eq!(on_server(&world), expected);
        assert_eq!(on_disk(&world, 0), expected);
        expected.extend(paths(&["out/", ".env=secret"]));
        assert_eq!(on_disk(&world, 1), expected);
        assert!(!world.kept.contains(&b"secret"[..]));
    }
}

/// This engine never forgets that no rule applied to `.env`. The random histories rarely do these
/// steps, so this shows that the simulator would notice.
#[test]
fn catches_an_engine_that_syncs_against_the_rules_forever() {
    let engine = Engine {
        is_ignored: |scan, _, rules, id, parent, name, is_folder| {
            name != ".env" && scan.is_ignored(rules, id, parent, name, is_folder)
        },
        ..Engine::default()
    };
    for (is_conflict, seed) in with_seeds([false, true]) {
        let mut world = world_with_env(engine, is_conflict, seed);
        world.disks[1].relocate(".env", "out/x");
        sync(&mut world);
        world.disks[1].relocate("out/x", ".env");
        let failure = world.catch_up(1).unwrap_err();
        assert!(failure.contains("which is ignored"), "{failure}");
    }
}

/// Both users wrote rules of their own before they had those of the other one. The second file has to
/// make room, and until the first one is there, no rule matches what both ignore.
#[test]
fn rules_that_make_room_for_others_are_missed_until_those_are_there() {
    let rules = [".gitignore=.env\nout", ".gitignore=.env\nout\n.gitignore"];
    // Something else can have to make room at the same time.
    let first = [&[][..], &[".env/x=0"]];
    let cases: [_; 4] = std::array::from_fn(|case| (rules[case % 2], first[case / 2]));
    for ((rules, first), seed) in with_seeds(cases) {
        let mut world = world(seed);
        add(&mut world, 0, first);
        world.catch_up(0).unwrap();
        add(&mut world, 0, &[ENV_RULES]);
        add(&mut world, 1, &[rules, ".env=secret"]);
        sync(&mut world);
        assert!(!world.kept.contains(&b"secret"[..]), "{rules:?}");
    }
}

type Change = fn(&mut Disk);

const RENAME: Change = |disk| disk.relocate(".env", "kept");
const DELETE: Change = |disk| drop(disk.remove(".env"));

/// `.env` is synced although a rule matches it, and the first user renames or deletes it. The second
/// device knows that, but has not done it yet.
fn world_with_changed_env(change: Change, seed: u128) -> World {
    let mut world = world(seed);
    add(&mut world, 0, &[".env=0"]);
    sync(&mut world);
    add(&mut world, 0, &[ENV_RULES]);
    sync(&mut world);
    change(&mut world.disks[0]);
    world.catch_up(0).unwrap();
    world.devices[1].scan(&world.disks[1]).unwrap();
    world.pull(1, None).unwrap();
    world
}

/// The second device does the next step and is killed before it records that. It does not start again
/// yet.
fn kill_second_device(world: &mut World) {
    let World {
        rng,
        server,
        devices,
        disks,
        kept,
        ..
    } = world;
    let killed = Some(Fault::Killed);
    devices[1]
        .sync_one(&mut disks[1], server, kept, rng, killed)
        .unwrap();
    assert!(world.disks[1].get(".env").is_none());
}

/// The second device renames it too, but is killed before it records that. What its user puts in the
/// old place then is no new version of that file, whatever happens to the file itself.
#[test]
fn what_takes_the_place_of_an_unrecorded_move_is_not_sent() {
    let cases: [Change; 4] = [
        |_| {},
        |disk| disk.relocate("kept", "again"),
        |disk| drop(disk.remove("kept")),
        |disk| disk.relocate("kept", ".git"),
    ];
    for (change, seed) in with_seeds(cases) {
        let mut world = world_with_changed_env(RENAME, seed);
        kill_second_device(&mut world);
        assert!(world.disks[1].get("kept").is_some());
        change(&mut world.disks[1]);
        add(&mut world, 1, &[".env=secret"]);
        world.devices[1].restart(&mut world.disks[1]).unwrap();
        while world.sync_one(1).unwrap() {}
        sync(&mut world);
        let mut expected = paths(&[ENV_RULES, "kept=0"]);
        assert_eq!(on_server(&world), expected);
        assert_eq!(on_disk(&world, 0), expected);
        expected.insert(".env=secret".into());
        if world.disks[1].get(".git").is_some() {
            expected.insert(".git=0".into());
        }
        assert_eq!(on_disk(&world, 1), expected);
    }
}

/// The same if the first user deletes it.
#[test]
fn what_takes_the_place_of_an_unrecorded_deletion_is_not_sent() {
    for seed in 0..32 {
        let mut world = world_with_changed_env(DELETE, seed);
        kill_second_device(&mut world);
        add(&mut world, 1, &[".env=secret"]);
        world.devices[1].restart(&mut world.disks[1]).unwrap();
        sync(&mut world);
        let mut expected = paths(&[ENV_RULES]);
        assert_eq!(on_server(&world), expected);
        assert_eq!(on_disk(&world, 0), expected);
        expected.insert(".env=secret".into());
        assert_eq!(on_disk(&world, 1), expected);
        assert!(!world.kept.contains(&b"secret"[..]));
    }
}

/// Before the second device renames it too, its user saves it as a new file. The device may have
/// planned the renaming already. The new version is synced like the old one.
#[test]
fn what_is_saved_as_a_new_file_before_a_move_arrives_is_synced() {
    for (is_planned, seed) in with_seeds([false, true]) {
        let mut world = world_with_changed_env(RENAME, seed);
        if is_planned {
            world.devices[1].restart(&mut world.disks[1]).unwrap();
        }
        world.disks[1].remove(".env");
        add(&mut world, 1, &[".env=saved"]);
        sync(&mut world);
        let expected = paths(&[ENV_RULES, "kept=0", ".env=saved"]);
        assert_eq!(on_server(&world), expected);
        assert_eq!(on_disk(&world, 0), expected);
        assert_eq!(on_disk(&world, 1), expected);
    }
}

/// The same if the first user deletes it.
#[test]
fn what_is_saved_as_a_new_file_before_a_deletion_arrives_is_synced() {
    for (is_planned, seed) in with_seeds([false, true]) {
        let mut world = world_with_changed_env(DELETE, seed);
        if is_planned {
            world.devices[1].restart(&mut world.disks[1]).unwrap();
        }
        world.disks[1].remove(".env");
        add(&mut world, 1, &[".env=saved"]);
        sync(&mut world);
        let expected = paths(&[ENV_RULES, ".env=saved"]);
        assert_eq!(on_server(&world), expected);
        assert_eq!(on_disk(&world, 0), expected);
        assert_eq!(on_disk(&world, 1), expected);
    }
}

/// The first user deletes a synced file that a rule matches. The second one has replaced it, swaps the
/// new one with another file and swaps them back. The device scans in between, but does not merge, so
/// for it the file never left.
#[test]
fn what_was_away_only_between_two_merges_is_still_synced() {
    let mut world = world(0);
    add(&mut world, 0, &["a=0", "b=0"]);
    sync(&mut world);
    add(&mut world, 0, &[".gitignore=/b"]);
    sync(&mut world);
    world.disks[0].remove("b");
    world.catch_up(0).unwrap();
    save(&mut world, 1, "b=saved", false);
    world.devices[1].scan(&world.disks[1]).unwrap();
    world.pull(1, None).unwrap();
    world.step(1, Some(Fault::RequestLost)).unwrap();
    assert_eq!(on_server(&world), paths(&["a=0", ".gitignore=/b"]));
    for _ in 0..2 {
        world.disks[1].swap("a", "b");
        world.devices[1].scan(&world.disks[1]).unwrap();
    }
    sync(&mut world);
    assert_eq!(
        on_server(&world),
        paths(&["a=0", "b=saved", ".gitignore=/b"])
    );
}

/// The second user has rules of their own, which cannot make room for those of the first one. Until
/// they do, only they count there: what they match is not sent, and it is as soon as they are edited.
#[test]
fn rules_that_cannot_make_room_still_count() {
    for seed in 0..32 {
        let mut world = world(seed);
        add(&mut world, 0, &[".gitignore=x"]);
        world.catch_up(0).unwrap();
        add(&mut world, 1, &[".gitignore=.env", ".env=secret", "x=1"]);
        let names_fail = Some(Fault::NamesFail);
        assert_eq!(world.sync_all(1, names_fail), Ok(1), "it sends `x`");
        assert_eq!(on_server(&world), paths(&[".gitignore=x", "x=1"]));
        add(&mut world, 1, &[".gitignore=other"]);
        assert_eq!(world.sync_all(1, names_fail), Ok(1), "it sends `.env`");
        sync(&mut world);
        let expected = [
            ".env=secret",
            ".gitignore (conflict)=other",
            ".gitignore=x",
            "x=1",
        ];
        assert_eq!(on_server(&world), paths(&expected));
    }
}

/// The second user puts rules back that made room for those of the first one, which are deleted. They
/// count again, also if they ignore themselves, so what they no longer match is sent.
#[test]
fn rules_that_are_put_back_after_making_room_count_again() {
    for seed in 0..32 {
        let mut world = world(seed);
        add(&mut world, 0, &[".gitignore=other"]);
        world.catch_up(0).unwrap();
        add(&mut world, 1, &[".gitignore=.gitignore\nmine", "mine=1"]);
        world.devices[1].scan(&world.disks[1]).unwrap();
        world.pull(1, None).unwrap();
        world.sync_one(1).unwrap();
        world.disks[1].relocate(".gitignore (conflict)", ".gitignore");
        assert!(world.disks[1].get(".gitignore").is_some());
        world.disks[0].remove(".gitignore");
        catch_up(&mut world, 0);
        catch_up(&mut world, 1);
        assert_eq!(on_server(&world), paths(&[]));
        add(&mut world, 1, &[".gitignore=.gitignore"]);
        sync(&mut world);
        assert_eq!(on_server(&world), paths(&["mine=1"]));
    }
}

/// The same, but the user changes the rules first, so that they no longer ignore themselves. They are
/// sent with the next sync, not only after another change.
#[test]
fn rules_that_are_put_back_without_ignoring_themselves_are_sent_at_once() {
    let mut world = world(0);
    add(&mut world, 0, &[".gitignore=other"]);
    world.catch_up(0).unwrap();
    add(&mut world, 1, &[".gitignore=.gitignore"]);
    world.devices[1].scan(&world.disks[1]).unwrap();
    world.pull(1, None).unwrap();
    world.sync_one(1).unwrap();
    world.disks[1].relocate(".gitignore (conflict)", ".gitignore");
    add(&mut world, 1, &[".gitignore=mine"]);
    world.disks[0].remove(".gitignore");
    world.catch_up(0).unwrap();
    world.catch_up(1).unwrap();
    assert_eq!(on_server(&world), paths(&[".gitignore=mine"]));
}

/// The first user swaps the names of `.env`, which is synced although a rule matches it, and `b`. The
/// second device has given one of them a detour when its user creates a new `.env`. That is no new
/// version of the old one, which is still on the disk, also if the first user has swapped them back.
#[test]
fn what_takes_a_place_during_a_detour_is_not_sent() {
    let mut detours = BTreeSet::new();
    for (is_swapped_back, seed) in with_seeds([false, true]) {
        let mut world = world(seed);
        add(&mut world, 0, &[".env=0", "b=1"]);
        sync(&mut world);
        add(&mut world, 0, &[ENV_RULES]);
        sync(&mut world);
        world.disks[0].swap(".env", "b");
        world.catch_up(0).unwrap();
        world.devices[1].scan(&world.disks[1]).unwrap();
        world.pull(1, None).unwrap();
        world.sync_one(1).unwrap();
        if world.disks[1].get(".env").is_some() {
            // The other one is on the detour.
            continue;
        }
        detours.insert(is_swapped_back);
        let mut expected = paths(&[ENV_RULES, ".env=1", "b=0"]);
        if is_swapped_back {
            world.disks[0].swap(".env", "b");
            world.catch_up(0).unwrap();
            world.pull(1, None).unwrap();
            // It plans, but its user is faster.
            world.devices[1].restart(&mut world.disks[1]).unwrap();
            expected = paths(&[ENV_RULES, ".env=0", "b=1"]);
        }
        add(&mut world, 1, &[".env=secret"]);
        sync(&mut world);
        assert_eq!(on_server(&world), expected);
        expected.insert(".env (conflict)=secret".into());
        assert_eq!(on_disk(&world, 1), expected);
    }
    assert_eq!(detours.len(), 2);
}

/// The move of the second user is undone, because the first one moved the other folder into it. Then
/// the first user moves both to where the second one has them. If the second one is not killed, that
/// wins against a new change there, so it has to do so after a restart too.
#[test]
fn a_restart_does_not_forget_the_old_place_of_an_undone_move() {
    let changes: [Change; 2] = [|disk| remove(disk, "a/b"), |disk| disk.relocate("a/b", "c")];
    let cases: [_; 4] = std::array::from_fn(|case| (changes[case % 2], case < 2));
    for ((change, is_killed), seed) in with_seeds(cases) {
        let mut world = world(seed);
        add(&mut world, 0, &["a/", "b/x=0"]);
        sync(&mut world);
        world.disks[0].relocate("a", "b/a");
        world.disks[1].relocate("b", "a/b");
        world.catch_up(0).unwrap();
        world.pull(1, None).unwrap();
        world.devices[1].restart(&mut world.disks[1]).unwrap();
        world.disks[0].relocate("b/a", "a");
        world.disks[0].relocate("b", "a/b");
        world.catch_up(0).unwrap();
        world.pull(1, None).unwrap();
        change(&mut world.disks[1]);
        if is_killed {
            world.devices[1].restart(&mut world.disks[1]).unwrap();
        }
        world.catch_up(1).unwrap();
        sync(&mut world);
        let expected = paths(&["a/", "a/b/", "a/b/x=0"]);
        assert_eq!(on_server(&world), expected);
        assert_eq!(on_disk(&world, 1), expected);
    }
}

/// The second user deletes a synced folder and makes it again, as every build does, or puts a copy in
/// its place. What was synced in it is there again, so nobody may lose it.
#[test]
fn what_is_synced_in_a_folder_stays_so_when_that_is_made_again() {
    let rules = [
        ".gitignore=out/",
        ".cloudignore=out/",
        ".gitignore=*.log",
        ".laguneignore=out/",
    ];
    for (rules, seed) in with_seeds(rules) {
        let mut world = world(seed);
        add(&mut world, 0, &["out/a.log=0"]);
        sync(&mut world);
        add(&mut world, 0, &[rules]);
        sync(&mut world);
        remove(&mut world.disks[1], "out");
        add(&mut world, 1, &["out/a.log=1"]);
        sync(&mut world);
        let expected = paths(&["out/", "out/a.log=1", rules]);
        assert_eq!(on_server(&world), expected);
        assert_eq!(on_disk(&world, 0), expected);
    }
}

/// `.env` stays ignored without a rule, because another user deleted that or because it made room. Then
/// a program saves it as a new file, as many do. Its user has moved nothing, so nothing may be sent.
#[test]
fn what_stays_ignored_does_so_when_it_is_saved_as_a_new_file() {
    for (path, seed) in with_seeds([".env", ".env (conflict)"]) {
        let mut world = world(seed);
        add(&mut world, 0, &[".gitignore=.env"]);
        sync(&mut world);
        add(&mut world, 1, &[".env=old"]);
        world.catch_up(1).unwrap();
        if path == ".env" {
            world.disks[0].remove(".gitignore");
        } else {
            add(&mut world, 0, &[".env=shared", ".git/index"]);
            let (id, bytes) = (FileId(1), Some(index(&[".env"])));
            world.disks[0].put(".git/index".into(), Entry { id, bytes });
        }
        sync(&mut world);
        assert!(world.disks[1].remove(path).is_some());
        add(&mut world, 1, &[&format!("{path}=secret")]);
        sync(&mut world);
        assert!(!world.kept.contains(&b"secret"[..]), "{path:?} was sent");
    }
}

/// The same if that happens right after it made room, before the device looks again. The old one can still
/// be there with another name, as a backup.
#[test]
fn what_just_made_room_stays_ignored_when_it_is_saved_as_a_new_file() {
    for (has_backup, seed) in with_seeds([false, true]) {
        let mut world = world(seed);
        add(&mut world, 0, &[".gitignore=.env"]);
        sync(&mut world);
        add(&mut world, 1, &[".env=old"]);
        world.catch_up(1).unwrap();
        add(&mut world, 0, &[".env=shared", ".git/index"]);
        let (id, bytes) = (FileId(1), Some(index(&[".env"])));
        world.disks[0].put(".git/index".into(), Entry { id, bytes });
        world.catch_up(0).unwrap();
        world.devices[1].scan(&world.disks[1]).unwrap();
        world.pull(1, None).unwrap();
        world.sync_one(1).unwrap();
        assert!(world.disks[1].get(".env (conflict)").is_some());
        save(&mut world, 1, ".env (conflict)=secret", has_backup);
        world.catch_up(1).unwrap();
        sync(&mut world);
        assert!(world.disks[1].has(b"secret"));
        assert!(!world.kept.contains(&b"secret"[..]), "seed {seed}");
    }
}

/// `x` is synced against a rule. Another user moves it, and the device does that too. Its user moves it back
/// and then saves a new `x` with a backup. The device moved the old one, so the new one follows the rule. But if
/// it was killed before it recorded that, and `x` is back before it starts again, it looks as if it had been
/// there all the time. Then the new one is a new version of it, and is sent.
#[test]
fn what_is_back_in_its_place_after_a_kill_has_never_left_it() {
    for (is_killed, seed) in with_seeds([false, true]) {
        let mut world = world(seed);
        add(&mut world, 0, &["x=0", "web/"]);
        sync(&mut world);
        add(&mut world, 1, &[".gitignore=x"]);
        world.catch_up(1).unwrap();
        world.disks[0].relocate("x", "web/y");
        world.catch_up(0).unwrap();
        world.devices[1].scan(&world.disks[1]).unwrap();
        world.pull(1, None).unwrap();
        let World {
            rng,
            server,
            devices,
            disks,
            kept,
            ..
        } = &mut world;
        let (device, disk) = (&mut devices[1], &mut disks[1]);
        let fault = is_killed.then_some(Fault::Killed);
        device.sync_one(disk, server, kept, rng, fault).unwrap();
        assert!(disk.get("web/y").is_some());
        disk.relocate("web/y", "x");
        if is_killed {
            device.restart(disk).unwrap();
        }
        disk.relocate("x", "web/backup");
        add(&mut world, 1, &["x=new"]);
        world.catch_up(1).unwrap();
        sync(&mut world);
        let is_sent = on_server(&world).contains("x=new");
        assert_eq!(is_sent, is_killed, "seed {seed}");
    }
}

/// The same if its user gives the old one its name back before the device looks again, or before it starts again
/// after a kill. Then nothing shows that the new one is in its place, but what was sent cannot be taken back.
/// If it is killed before `.env` makes room, that looks the same to the device. So the new one stays ignored
/// then too, until its user moves it.
#[test]
fn what_just_made_room_and_went_back_stays_ignored_when_it_is_saved_as_a_new_file() {
    let cases = [(true, false), (true, true), (false, true)];
    for ((has_made_room, is_killed), seed) in with_seeds(cases) {
        let mut world = world(seed);
        add(&mut world, 0, &[".gitignore=.env"]);
        sync(&mut world);
        add(&mut world, 1, &[".env=old"]);
        world.catch_up(1).unwrap();
        add(&mut world, 0, &[".env=shared", ".git/index"]);
        let (id, bytes) = (FileId(1), Some(index(&[".env"])));
        world.disks[0].put(".git/index".into(), Entry { id, bytes });
        world.catch_up(0).unwrap();
        world.devices[1].scan(&world.disks[1]).unwrap();
        world.pull(1, None).unwrap();
        world.devices[1].prepare(&mut world.disks[1]).unwrap();
        // It stores what it wants to do before it does anything.
        let mut stored = world.devices[1].stored(1);
        if has_made_room {
            world.sync_one(1).unwrap();
            world.disks[1].relocate(".env (conflict)", ".env");
        }
        add(&mut world, 1, &[".env (conflict)=secret"]);
        if is_killed {
            stored.restart(&mut world.disks[1]).unwrap();
            world.devices[1] = stored;
        }
        world.catch_up(1).unwrap();
        sync(&mut world);
        let case = format!("made room {has_made_room}, killed {is_killed}, seed {seed}");
        assert!(world.disks[1].has(b"old") && world.disks[1].has(b"secret"));
        for secret in [&b"old"[..], b"secret"] {
            assert!(!world.kept.contains(secret), "{case}");
        }
        world.users.contradicted = true;
        assert_eq!(world.settle(), Ok(()), "{case}");
        world.disks[1].relocate(".env (conflict)", "moved");
        sync(&mut world);
        assert!(on_server(&world).contains("moved=secret"), "{case}");
    }
}

/// The device wants to give a file a conflict name. Before it is sent, its user makes a rule that matches this
/// name, and may be faster and give the file exactly this name. A plan is no reason to send it, and neither is
/// that the device did it. Only what was saved as a new version of something synced is sent, but only if the
/// device has renamed it, because its user would have done that with the rule in mind.
#[test]
fn a_planned_name_is_no_reason_to_send_what_a_rule_matches() {
    let cases: [_; 12] = std::array::from_fn(|case| (case % 3, case / 3 % 2 == 1, case / 6 == 1));
    for ((order, is_killed, is_new_version), seed) in with_seeds(cases) {
        let mut world = world(seed);
        add(&mut world, 0, &["z=0"]);
        if is_new_version {
            add(&mut world, 0, &[".env=0"]);
        }
        sync(&mut world);
        for (device, file) in [(0, ".env=shared"), (1, ".env=secret")] {
            if is_new_version {
                world.disks[device].remove(".env");
            }
            add(&mut world, device, &[file]);
        }
        world.catch_up(0).unwrap();
        world.devices[1].scan(&world.disks[1]).unwrap();
        world.pull(1, None).unwrap();
        world.devices[1].prepare(&mut world.disks[1]).unwrap();
        match order {
            0 => {
                add(&mut world, 1, &[".gitignore=.env*"]);
                world.disks[1].relocate(".env", ".env (conflict)");
            }
            1 => {
                world.disks[1].relocate(".env", ".env (conflict)");
                add(&mut world, 1, &[".gitignore=.env*"]);
            }
            _ => {
                world.sync_one(1).unwrap();
                assert!(world.disks[1].get(".env (conflict)").is_some());
                add(&mut world, 1, &[".gitignore=.env*"]);
            }
        }
        if is_killed {
            let mut stored = world.devices[1].stored(1);
            stored.restart(&mut world.disks[1]).unwrap();
            world.devices[1] = stored;
        }
        world.catch_up(1).unwrap();
        sync(&mut world);
        let case = format!("order {order}, killed {is_killed}, seed {seed}");
        assert!(world.disks[1].has(b"secret"), "{case}");
        let is_sent = world.kept.contains(&b"secret"[..]);
        assert_eq!(is_sent, is_new_version && order == 2, "{case}");
        world.users.contradicted = true;
        assert_eq!(world.settle(), Ok(()), "{case}");
    }
}

/// The other way round, a rule matches `.env`, but not the conflict name that its user gives it. That looks like
/// what the device had planned, so it stays ignored. Any other name ends that.
#[test]
fn what_its_user_gives_the_planned_name_stays_ignored_until_it_is_renamed() {
    for (is_killed, seed) in with_seeds([false, true]) {
        let mut world = world(seed);
        add(&mut world, 0, &[".env=shared"]);
        world.catch_up(0).unwrap();
        add(&mut world, 1, &[".gitignore=.env", ".env=mine"]);
        world.devices[1].scan(&world.disks[1]).unwrap();
        world.pull(1, None).unwrap();
        world.devices[1].prepare(&mut world.disks[1]).unwrap();
        world.disks[1].relocate(".env", ".env (conflict)");
        if is_killed {
            let mut stored = world.devices[1].stored(1);
            stored.restart(&mut world.disks[1]).unwrap();
            world.devices[1] = stored;
        }
        world.users.contradicted = true;
        assert_eq!(world.settle(), Ok(()));
        assert!(world.disks[1].has(b"mine") && !world.kept.contains(&b"mine"[..]));
        world.disks[1].relocate(".env (conflict)", "mine");
        sync(&mut world);
        assert!(on_server(&world).contains("mine=mine"), "seed {seed}");
    }
}

/// `.env` was told to make room, but its user has moved it away, before or after that. As soon as the device has
/// seen that, nothing is left of the plan, so something new with the conflict name is sent.
#[test]
fn a_conflict_name_that_was_only_planned_does_not_stay_ignored() {
    for (has_made_room, seed) in with_seeds([false, true]) {
        let mut world = world(seed);
        add(&mut world, 0, &[".gitignore=.env"]);
        sync(&mut world);
        add(&mut world, 1, &[".env=old"]);
        world.catch_up(1).unwrap();
        add(&mut world, 0, &[".env=shared", ".git/index"]);
        let (id, bytes) = (FileId(1), Some(index(&[".env"])));
        world.disks[0].put(".git/index".into(), Entry { id, bytes });
        world.catch_up(0).unwrap();
        world.devices[1].scan(&world.disks[1]).unwrap();
        world.pull(1, None).unwrap();
        world.devices[1].prepare(&mut world.disks[1]).unwrap();
        if has_made_room {
            world.sync_one(1).unwrap();
        }
        let name = [".env", ".env (conflict)"][usize::from(has_made_room)];
        world.disks[1].relocate(name, "mine");
        sync(&mut world);
        add(&mut world, 1, &[".env (conflict)=new"]);
        sync(&mut world);
        let now = on_server(&world);
        assert!(now.contains(".env (conflict)=new"), "seed {seed}: {now:?}");
    }
}

/// `.env` stays ignored without a rule and is told to make room for another one. Its user gives it its old name
/// back and saves something new with the conflict name. Then the other one is deleted, so nothing is in the way
/// any more. Both files stay ignored.
#[test]
fn what_went_back_stays_ignored_beside_what_has_its_conflict_name() {
    for ((), seed) in with_seeds([()]) {
        let mut world = world(seed);
        add(&mut world, 0, &[".gitignore=.env"]);
        sync(&mut world);
        add(&mut world, 1, &[".env=old"]);
        world.catch_up(1).unwrap();
        world.disks[0].remove(".gitignore");
        sync(&mut world);
        add(&mut world, 0, &[".env=shared"]);
        world.catch_up(0).unwrap();
        world.devices[1].scan(&world.disks[1]).unwrap();
        world.pull(1, None).unwrap();
        world.sync_one(1).unwrap();
        world.disks[1].relocate(".env (conflict)", ".env");
        add(&mut world, 1, &[".env (conflict)=secret"]);
        world.disks[0].remove(".env");
        world.catch_up(0).unwrap();
        world.pull(1, None).unwrap();
        world.catch_up(1).unwrap();
        sync(&mut world);
        for secret in [&b"old"[..], b"secret"] {
            assert!(world.disks[1].has(secret), "seed {seed}");
            assert!(!world.kept.contains(secret), "seed {seed}");
        }
    }
}

/// `web/.env` stays ignored without a rule. Its user swaps `web` with a folder in `.git`, where nobody looks, and
/// in which something has the same name. That stays ignored too now, but `web` is not the other one made again,
/// so its `.env` still does so when `web` is somewhere else.
#[test]
fn what_stays_ignored_does_so_after_its_folder_was_swapped_with_a_hidden_one() {
    for (goes_back, seed) in with_seeds([false, true]) {
        let mut world = world(seed);
        add(&mut world, 0, &["web/x=0", "web/.gitignore=.env"]);
        sync(&mut world);
        add(&mut world, 1, &["web/.env=secret", ".git/web/.env=other"]);
        world.catch_up(1).unwrap();
        world.disks[0].remove("web/.gitignore");
        sync(&mut world);
        world.disks[1].swap("web", ".git/web");
        sync(&mut world);
        if goes_back {
            world.disks[1].swap("web", ".git/web");
        } else {
            world.disks[1].relocate(".git/web", "back");
        }
        world.catch_up(1).unwrap();
        sync(&mut world);
        assert!(world.disks[1].has(b"secret"));
        for secret in [&b"secret"[..], b"other"] {
            assert!(!world.kept.contains(secret), "{goes_back}, seed {seed}");
        }
    }
}

/// The same if its user puts the folder where nobody looks, saves the file there and brings the folder back.
/// In the root, the name `.git` also gives the folder a new id, because the others still have it.
#[test]
fn what_stays_ignored_does_so_when_its_folder_was_ignored_meanwhile() {
    let hidden = [".git", "out/web"];
    let cases: [_; 6] = std::array::from_fn(|case| (hidden[case % 2], case / 2));
    for ((hidden, saves), seed) in with_seeds(cases) {
        let mut world = world(seed);
        add(&mut world, 0, &[".cloudignore=out", "web/x=0"]);
        add(&mut world, 0, &["web/.gitignore=.env"]);
        sync(&mut world);
        add(&mut world, 1, &["web/.env=old", "out/"]);
        world.catch_up(1).unwrap();
        world.disks[0].remove("web/.gitignore");
        sync(&mut world);
        world.disks[1].relocate("web", hidden);
        sync(&mut world);
        let env = format!("{hidden}/.env");
        match saves {
            0 => {}
            1 => drop(world.disks[1].remove(&env)),
            _ => world.disks[1].relocate(&env, "backup"),
        }
        add(&mut world, 1, &[&format!("{env}=secret")]);
        sync(&mut world);
        world.disks[1].relocate(hidden, "web");
        world.catch_up(1).unwrap();
        sync(&mut world);
        assert!(world.disks[0].has(b"0"));
        assert!(world.disks[1].has(b"secret"));
        let is_sent = world.kept.contains(&b"secret"[..]);
        assert!(!is_sent, "{hidden}, case {saves}, seed {seed}");
    }
}

/// `.env` is a folder that stays ignored in one that others have deleted. Its user moves both and gives it
/// the place of the other one. So what is in it was never in the place of anything ignored, also if it has
/// the same name.
#[test]
fn what_takes_the_place_of_a_folder_with_something_ignored_is_synced() {
    for (elsewhere, seed) in with_seeds([".git", "old"]) {
        let mut world = world(seed);
        add(&mut world, 0, &[".gitignore=.env", "web/x=0"]);
        sync(&mut world);
        add(&mut world, 1, &["web/.env/.env=1"]);
        world.catch_up(1).unwrap();
        world.disks[0].remove(".gitignore");
        remove(&mut world.disks[0], "web");
        sync(&mut world);
        assert!(world.disks[1].has(b"1"));
        world.disks[1].relocate("web/.env", "new");
        world.disks[1].relocate("web", elsewhere);
        world.disks[1].relocate("new", "web");
        for _ in 0..2 {
            world.catch_up(1).unwrap();
        }
        sync(&mut world);
        assert!(on_server(&world).contains("web/.env=1"), "seed {seed}");
    }
}

/// `a/.env` and `b/.env` stay ignored without a rule. Their user takes the second one away, moves the first one
/// somewhere and saves it anew. That may be a program that keeps a backup, so the new one stays ignored, also if
/// the old one is in the place of the second one now, and if the device looks before the new one is there. But
/// if it syncs before that, the new one is just a new file, and the simulator must not accept less.
#[test]
fn what_is_saved_anew_stays_ignored_when_the_old_one_takes_the_place_of_another() {
    let cases: [_; 6] = std::array::from_fn(|case| (["backup", "b/.env"][case % 2], case / 2));
    for ((backup, looks), seed) in with_seeds(cases) {
        let mut world = world(seed);
        add(&mut world, 0, &[".gitignore=.env", "a/x=0", "b/x=0"]);
        sync(&mut world);
        add(&mut world, 1, &["a/.env=1", "b/.env=2"]);
        world.catch_up(1).unwrap();
        world.disks[0].remove(".gitignore");
        sync(&mut world);
        world.disks[1].remove("b/.env");
        world.disks[1].relocate("a/.env", backup);
        match looks {
            0 => {}
            1 => world.devices[1].scan(&world.disks[1]).unwrap(),
            _ => drop(world.catch_up(1).unwrap()),
        }
        add(&mut world, 1, &["a/.env=3"]);
        world.devices[1].scan(&world.disks[1]).unwrap();
        let folder = world.disks[1].get("a").unwrap().id;
        let may_stay = world.devices[1].stays(&(folder, ".env".into()));
        sync(&mut world);
        let is_sent = on_server(&world).contains("a/.env=3");
        assert_eq!(is_sent, looks == 2, "{backup}, looks {looks}, seed {seed}");
        assert_eq!(may_stay, !is_sent, "{backup}, looks {looks}, seed {seed}");
        world.users.contradicted = true;
        let result = world.settle();
        assert_eq!(result, Ok(()), "{backup}, looks {looks}, seed {seed}");
    }
}

/// `web/.env` stays ignored without a rule. Its user moves `web` away and creates another one with a new
/// `.env`. If the old one is seen elsewhere, the new one is synced. But nobody looks into an ignored
/// folder, so from there it counts as deleted and made again. Then `.env` stays ignored until its user
/// moves it, and the simulator must not call that a mistake.
#[test]
fn what_takes_the_place_of_a_hidden_folder_may_stay_ignored() {
    for (elsewhere, seed) in with_seeds(["old", "out/.git/web"]) {
        let is_hidden = elsewhere != "old";
        let mut world = world(seed);
        add(&mut world, 0, &[".gitignore=.env", "web/x=0"]);
        sync(&mut world);
        add(&mut world, 1, &["web/.env=1", "out/.git/"]);
        world.catch_up(1).unwrap();
        world.disks[0].remove(".gitignore");
        sync(&mut world);
        world.disks[1].relocate("web", elsewhere);
        add(&mut world, 1, &["web/.env=2"]);
        // The first scan does not know yet that the old one was only moved.
        for _ in 0..2 {
            world.catch_up(1).unwrap();
        }
        sync(&mut world);
        let web = world.disks[1].get("web").unwrap().id;
        let may_stay = world.devices[1].stays(&(web, ".env".into()));
        assert_eq!(may_stay, is_hidden, "seed {seed}");
        let is_sent = on_server(&world).contains("web/.env=2");
        assert_eq!(is_sent, !is_hidden, "seed {seed}");
        world.users.contradicted = true;
        assert_eq!(world.settle(), Ok(()), "{elsewhere}, seed {seed}");
        world.disks[1].relocate("web/.env", "moved");
        sync(&mut world);
        assert!(on_server(&world).contains("moved=2"), "seed {seed}");
    }
}

/// The old `.env` is not in the hidden folder any more, and the rules go where it is now. A new one still has
/// its old place.
#[test]
fn what_takes_a_place_in_a_hidden_folder_may_stay_ignored() {
    for seed in 0..32 {
        let mut world = world(seed);
        add(
            &mut world,
            0,
            &[".gitignore=.env", ".cloudignore=old", "web/x=0"],
        );
        sync(&mut world);
        add(&mut world, 1, &["web/.env=1", "out/.git/"]);
        world.catch_up(1).unwrap();
        world.disks[0].remove(".gitignore");
        sync(&mut world);
        world.disks[1].relocate("web", "out/.git/web");
        world.disks[1].relocate("out/.git/web/.env", "old");
        sync(&mut world);
        world.disks[0].remove(".cloudignore");
        sync(&mut world);
        add(&mut world, 1, &["out/.git/web/.env=2"]);
        world.disks[1].relocate("out/.git/web", "web");
        sync(&mut world);
        assert!(!on_server(&world).contains("web/.env=2"), "seed {seed}");
        world.users.contradicted = true;
        assert_eq!(world.settle(), Ok(()), "seed {seed}");
    }
}

/// The same with a folder that others have deleted and that is only left because of its `.env`. Another one
/// has its name since, so it is `web (conflict)` now. Nothing but that place says where it was last.
#[test]
fn what_takes_the_place_of_a_hidden_folder_that_made_room_may_stay_ignored() {
    for (elsewhere, seed) in with_seeds(["old", "out/.git/web"]) {
        let is_hidden = elsewhere != "old";
        let mut world = world(seed);
        add(&mut world, 0, &["web/.gitignore=.env", "other/x=0"]);
        sync(&mut world);
        add(&mut world, 1, &["web/.env=1", "out/.git/"]);
        world.catch_up(1).unwrap();
        remove(&mut world.disks[0], "web");
        world.disks[0].relocate("other", "web");
        sync(&mut world);
        world.disks[1].relocate("web (conflict)", elsewhere);
        add(&mut world, 1, &["web (conflict)/.env=2"]);
        for _ in 0..2 {
            world.catch_up(1).unwrap();
        }
        sync(&mut world);
        let is_sent = on_server(&world).contains("web (conflict)/.env=2");
        assert_eq!(is_sent, !is_hidden, "seed {seed}");
        world.users.contradicted = true;
        assert_eq!(world.settle(), Ok(()), "{elsewhere}, seed {seed}");
        world.disks[1].relocate("web (conflict)/.env", "moved");
        sync(&mut world);
        assert!(on_server(&world).contains("moved=2"), "seed {seed}");
    }
    // Where the gate saw it.
    assert_eq!(
        crate::check(16744285055876859302, Engine::default()),
        Ok(())
    );
}

/// The same if it stays ignored without a rule already and has to make room. Before it does, its user
/// saves it, and what it had to make room for is gone again.
#[test]
fn what_is_about_to_make_room_stays_ignored_when_it_is_saved_as_a_new_file() {
    for (has_backup, seed) in with_seeds([false, true]) {
        let mut world = world(seed);
        add(&mut world, 0, &[".gitignore=.env"]);
        sync(&mut world);
        add(&mut world, 1, &[".env=old"]);
        world.catch_up(1).unwrap();
        world.disks[0].remove(".gitignore");
        sync(&mut world);
        add(&mut world, 0, &[".env=shared"]);
        world.catch_up(0).unwrap();
        world.pull(1, None).unwrap();
        // It plans, but its user is faster.
        for _ in 0..2 {
            world.devices[1].restart(&mut world.disks[1]).unwrap();
        }
        save(&mut world, 1, ".env=secret", has_backup);
        world.disks[0].remove(".env");
        world.catch_up(0).unwrap();
        sync(&mut world);
        assert!(world.disks[1].has(b"secret"));
        let is_sent = world.kept.contains(&b"secret"[..]);
        assert!(!is_sent, "backup {has_backup}, seed {seed}");
    }
}

/// The same if it has just made room when its user puts the folder where nobody looks. In there, a program
/// can also save it as a new file, before the device looks again or after that.
#[test]
fn what_just_made_room_stays_ignored_when_its_folder_is_ignored_meanwhile() {
    let hidden = [".git", "out/web"];
    let cases: [_; 6] = std::array::from_fn(|case| (hidden[case % 2], case / 2));
    for ((hidden, saves), seed) in with_seeds(cases) {
        let mut world = world(seed);
        add(&mut world, 0, &[".cloudignore=out", "web/x=0"]);
        add(&mut world, 0, &["web/.gitignore=.env"]);
        sync(&mut world);
        let first = if saves == 0 { "secret" } else { "old" };
        add(&mut world, 1, &[&format!("web/.env={first}"), "out/"]);
        world.catch_up(1).unwrap();
        world.disks[0].remove("web/.gitignore");
        sync(&mut world);
        add(&mut world, 0, &["web/.env=shared"]);
        world.catch_up(0).unwrap();
        world.devices[1].scan(&world.disks[1]).unwrap();
        world.pull(1, None).unwrap();
        world.sync_one(1).unwrap();
        assert!(world.disks[1].get("web/.env (conflict)").is_some());
        world.disks[1].relocate("web", hidden);
        if saves != 1 {
            sync(&mut world);
        }
        if saves > 0 {
            let path = format!("{hidden}/.env (conflict)");
            world.disks[1].relocate(&path, "backup");
            add(&mut world, 1, &[&format!("{path}=secret")]);
            sync(&mut world);
        }
        world.disks[1].relocate(hidden, "back");
        world.catch_up(1).unwrap();
        sync(&mut world);
        assert!(world.disks[1].has(b"secret"));
        let is_sent = world.kept.contains(&b"secret"[..]);
        assert!(!is_sent, "{hidden}, case {saves}, seed {seed}");
    }
}

/// The same if something new is noted about the old one, which is seen elsewhere by then: it makes room
/// there, or a conflict keeps it. Nobody has looked into the ignored folder since, so its place in there
/// still counts.
#[test]
fn what_stays_ignored_in_an_ignored_folder_does_so_whatever_happens_to_the_old_one() {
    let hidden = [".git", "out/web"];
    let cases: [_; 4] = std::array::from_fn(|case| (hidden[case % 2], case / 2 == 1));
    for ((hidden, makes_room), seed) in with_seeds(cases) {
        let mut world = world(seed);
        add(&mut world, 0, &[".cloudignore=out", "web/x=0"]);
        add(&mut world, 0, &["web/.gitignore=.env"]);
        sync(&mut world);
        add(&mut world, 1, &["web/.env=old", "out/"]);
        world.catch_up(1).unwrap();
        world.disks[0].remove("web/.gitignore");
        sync(&mut world);
        world.disks[1].relocate("web", hidden);
        world.disks[1].relocate(&format!("{hidden}/.env"), "backup");
        add(&mut world, 1, &[&format!("{hidden}/.env=secret")]);
        if makes_room {
            add(&mut world, 0, &["backup=other"]);
            world.catch_up(0).unwrap();
            sync(&mut world);
            assert!(world.disks[1].get("backup (conflict)").is_some());
        } else {
            sync(&mut world);
            world.disks[0].remove("backup");
            world.catch_up(0).unwrap();
            add(&mut world, 1, &["backup=edited"]);
            sync(&mut world);
            assert!(world.disks[0].has(b"edited"));
        }
        world.disks[1].relocate(hidden, "back");
        world.catch_up(1).unwrap();
        sync(&mut world);
        assert!(world.disks[1].has(b"secret"));
        let is_sent = world.kept.contains(&b"secret"[..]);
        assert!(!is_sent, "{hidden}, {makes_room}, seed {seed}");
    }
}

/// The user deletes a folder, gives another synced one its place and puts a new `.env` in there. Only the
/// old one had one that was synced, so a rule that comes later still counts.
#[test]
fn what_is_new_in_a_synced_folder_follows_the_rules_also_in_the_place_of_another() {
    for (path, seed) in with_seeds([".env", "in/.env"]) {
        let mut world = world(seed);
        add(&mut world, 0, &[&format!("old/{path}=0"), "new/in/x=0"]);
        sync(&mut world);
        remove(&mut world.disks[1], "old");
        world.disks[1].relocate("new", "old");
        add(&mut world, 1, &[&format!("old/{path}=secret")]);
        // It plans, but its user is faster.
        world.devices[1].restart(&mut world.disks[1]).unwrap();
        add(&mut world, 1, &[".gitignore=.env"]);
        sync(&mut world);
        assert!(world.disks[1].has(b"secret"));
        assert!(!world.kept.contains(&b"secret"[..]), "{path}, seed {seed}");
    }
}

/// The same if one of them takes the place of another one, as with old logs. Which one the engine looks
/// at first depends on the ids, so on the seed.
#[test]
fn what_stays_ignored_does_so_when_it_takes_the_place_of_another() {
    for seed in 0..32 {
        let mut world = world(seed);
        add(&mut world, 0, &[".gitignore=a*"]);
        sync(&mut world);
        add(&mut world, 1, &["a=1", "a.1=0"]);
        world.catch_up(1).unwrap();
        world.disks[0].remove(".gitignore");
        sync(&mut world);
        for bytes in ["2", "3"] {
            assert!(world.disks[1].remove("a.1").is_some());
            world.disks[1].relocate("a", "a.1");
            add(&mut world, 1, &[&format!("a={bytes}")]);
            sync(&mut world);
        }
        assert_eq!(on_disk(&world, 1), paths(&["a=3", "a.1=2"]));
        assert_eq!(on_server(&world), paths(&[]));
    }
}

/// The same if the folder is made again with it, or if it is a folder itself, as `npm ci` does. After
/// its user has moved it, the rules decide as before.
#[test]
fn what_stays_ignored_does_so_when_its_folder_is_made_again() {
    let cases = [("web/.env", "web"), ("node_modules/x", "node_modules")];
    for ((path, folder), seed) in with_seeds(cases) {
        let mut world = world(seed);
        add(&mut world, 0, &[".gitignore=.env\nnode_modules", "web/x=0"]);
        sync(&mut world);
        add(&mut world, 1, &[&format!("{path}=old")]);
        world.catch_up(1).unwrap();
        world.disks[0].remove(".gitignore");
        sync(&mut world);
        for bytes in ["secret", "newer"] {
            remove(&mut world.disks[1], folder);
            add(&mut world, 1, &["web/x=0", &format!("{path}={bytes}")]);
            sync(&mut world);
            assert_eq!(on_server(&world), paths(&["web/", "web/x=0"]));
            assert!(world.disks[1].has(bytes.as_bytes()));
        }
        world.disks[1].relocate(path, "notes");
        sync(&mut world);
        assert!(world.disks[0].has(b"newer"));
    }
}

/// Here the folder is synced after it was made again, and only then the file is saved in it. Until then
/// nothing is in its place, as if its user had deleted it and later created another one.
#[test]
#[ignore = "whether the place in the old folder still counts then is not decided"]
fn what_stays_ignored_does_so_when_its_folder_was_synced_again_before_it() {
    for seed in 0..32 {
        let mut world = world(seed);
        add(&mut world, 0, &[".gitignore=.env", "web/x=0"]);
        sync(&mut world);
        add(&mut world, 1, &["web/.env=old"]);
        world.catch_up(1).unwrap();
        world.disks[0].remove(".gitignore");
        sync(&mut world);
        remove(&mut world.disks[1], "web");
        add(&mut world, 1, &["web/x=0"]);
        sync(&mut world);
        add(&mut world, 1, &["web/.env=secret"]);
        sync(&mut world);
        assert!(!world.kept.contains(&b"secret"[..]), "seed {seed}");
    }
}

/// The same if the others have deleted the folder, so that it is only there because of what is ignored
/// in it.
#[test]
fn what_stays_ignored_does_so_when_its_deleted_folder_is_made_again() {
    for (within, seed) in with_seeds(["web", "web/deep"]) {
        let mut world = world(seed);
        let [file, env] = ["x", ".env"].map(|name| format!("{within}/{name}"));
        add(&mut world, 0, &[".gitignore=.env", &format!("{file}=0")]);
        sync(&mut world);
        add(&mut world, 1, &[&format!("{env}=old")]);
        world.catch_up(1).unwrap();
        world.disks[0].remove(".gitignore");
        remove(&mut world.disks[0], "web");
        sync(&mut world);
        assert!(world.disks[1].has(b"old"));
        remove(&mut world.disks[1], "web");
        let new = [format!("{file}=1"), format!("{env}=secret")];
        add(&mut world, 1, &new.each_ref().map(|entry| &**entry));
        sync(&mut world);
        assert!(world.disks[0].has(b"1"));
        assert!(world.disks[1].has(b"secret"));
        assert!(!world.kept.contains(&b"secret"[..]), "seed {seed}");
    }
}

/// What was synced in such a folder is something new after that, so the rules decide about it.
#[test]
fn what_was_synced_in_a_deleted_folder_is_ignored_when_that_is_made_again() {
    for seed in 0..32 {
        let mut world = world(seed);
        add(&mut world, 0, &["web/x=0", "web/.env=old"]);
        sync(&mut world);
        add(&mut world, 0, &[".gitignore=.env"]);
        sync(&mut world);
        remove(&mut world.disks[0], "web");
        world.catch_up(0).unwrap();
        // The second device knows about it, but has done nothing yet.
        world.pull(1, None).unwrap();
        remove(&mut world.disks[1], "web");
        add(&mut world, 1, &["web/x=1", "web/.env=secret"]);
        sync(&mut world);
        assert!(world.disks[0].has(b"1"));
        assert!(world.disks[1].has(b"secret"));
        assert!(!world.kept.contains(&b"secret"[..]), "seed {seed}");
    }
}

/// And if it is saved once more before the server knows that the old folder is gone.
#[test]
fn what_stays_ignored_does_so_when_it_is_saved_while_its_folder_is_made_again() {
    let cases = [(false, 1), (false, 2), (false, 3), (true, 1), (true, 2)];
    for ((is_deleted, steps), seed) in with_seeds(cases) {
        let mut world = world(seed);
        add(&mut world, 0, &[".gitignore=.env", "web/x=0"]);
        sync(&mut world);
        add(&mut world, 1, &["web/.env=old"]);
        world.catch_up(1).unwrap();
        world.disks[0].remove(".gitignore");
        if is_deleted {
            remove(&mut world.disks[0], "web");
        }
        sync(&mut world);
        remove(&mut world.disks[1], "web");
        add(&mut world, 1, &["web/x=1", "web/.env=new"]);
        world.devices[1].scan(&world.disks[1]).unwrap();
        world.pull(1, None).unwrap();
        for _ in 0..steps {
            world.sync_one(1).unwrap();
        }
        save(&mut world, 1, "web/.env=secret", false);
        sync(&mut world);
        assert!(world.disks[1].has(b"secret"));
        for bytes in ["new", "secret"] {
            let is_sent = world.kept.contains(bytes.as_bytes());
            assert!(
                !is_sent,
                "{bytes}, {is_deleted}, {steps} steps, seed {seed}"
            );
        }
    }
}

/// Both users create the folder `web`, so that of the second one makes room. The rule does not match
/// its new name, but it was not its user who moved it.
#[test]
fn what_is_ignored_in_a_folder_that_makes_room_is_not_sent() {
    for seed in 0..32 {
        let mut world = world(seed);
        add(&mut world, 0, &[".gitignore=/web/.env"]);
        sync(&mut world);
        add(&mut world, 0, &["web/x=0"]);
        add(&mut world, 1, &["web/x=1", "web/.env=secret"]);
        sync(&mut world);
        assert!(world.disks[1].has(b"secret"));
        assert!(!world.kept.contains(&b"secret"[..]));
    }
}

/// The first user renames a folder and changes the rule to its new name. Both arrive one by one, and
/// the rule can be the first. It matches the `.env` of the second user before and after that, so this
/// must not be sent.
#[test]
fn what_is_ignored_stays_so_when_its_folder_is_renamed_together_with_the_rule() {
    for seed in 0..32 {
        let mut world = world(seed);
        add(&mut world, 0, &[".gitignore=/web/.env", "web/x=0"]);
        sync(&mut world);
        add(&mut world, 1, &["web/.env=secret"]);
        world.catch_up(1).unwrap();
        world.disks[0].relocate("web", "www");
        add(&mut world, 0, &[".gitignore=/www/.env"]);
        world.catch_up(0).unwrap();
        world.catch_up(1).unwrap();
        assert!(world.disks[1].has(b"secret"));
        assert!(!world.kept.contains(&b"secret"[..]), "seed {seed}");
    }
}

/// The second user moves a folder to where the first one has just forbidden something. The server still
/// has it in the old place, where nobody forbids anything.
#[test]
fn what_is_forbidden_where_its_folder_goes_is_not_sent() {
    for seed in 0..32 {
        let mut world = world(seed);
        add(&mut world, 0, &["a/web/x=0", "b/x=0"]);
        sync(&mut world);
        add(&mut world, 0, &["b/.gitignore=.env"]);
        world.catch_up(0).unwrap();
        world.disks[1].relocate("a/web", "b/web");
        add(&mut world, 1, &["b/web/.env=secret", "b/web/y=1"]);
        world.catch_up(1).unwrap();
        assert!(world.disks[1].has(b"secret"));
        assert!(!world.kept.contains(&b"secret"[..]), "seed {seed}");
        assert!(world.kept.contains(&b"1"[..]), "seed {seed}");
    }
}

/// The first user renames a folder and changes the rule to its new name, but the server gets that one by
/// one. If the second device syncs in between, no rule matches the `.env` there.
#[test]
fn what_is_ignored_stays_so_between_a_renaming_and_its_rule() {
    for (steps, seed) in with_seeds([1, 2]) {
        let mut world = world(seed);
        add(&mut world, 0, &[".gitignore=/web/.env", "web/x=0"]);
        sync(&mut world);
        add(&mut world, 1, &["web/.env=secret"]);
        world.catch_up(1).unwrap();
        world.disks[0].relocate("web", "www");
        add(&mut world, 0, &[".gitignore=/www/.env"]);
        world.devices[0].scan(&world.disks[0]).unwrap();
        world.pull(0, None).unwrap();
        for _ in 0..steps {
            world.sync_one(0).unwrap();
        }
        world.catch_up(1).unwrap();
        let is_sent = world.kept.contains(&b"secret"[..]);
        assert!(!is_sent, "{steps} steps, seed {seed}");
    }
}

/// Both users change the same file with rules, so that of the second one gets a conflict name. Only
/// that one forbids `.env`.
#[test]
fn what_only_the_rules_forbid_that_lost_a_conflict_is_not_sent() {
    for seed in 0..32 {
        let mut world = world(seed);
        add(&mut world, 0, &[".gitignore=a"]);
        sync(&mut world);
        add(&mut world, 0, &[".gitignore=a\nb"]);
        world.catch_up(0).unwrap();
        add(&mut world, 1, &[".gitignore=a\n.env", ".env=secret"]);
        world.catch_up(1).unwrap();
        assert!(!world.kept.contains(&b"secret"[..]), "seed {seed}");
    }
}

/// The second device has a folder `web` of its own when it logs in, but not the rules of the others.
/// They forbid `/web/.env`, but the folder has made room before they arrive, so they do not match it.
#[test]
#[ignore = "the rules would have to arrive before a folder makes room, and how is not decided"]
fn what_is_forbidden_before_its_folder_made_room_is_not_sent() {
    for seed in 0..32 {
        let mut world = world(seed);
        add(&mut world, 0, &[".gitignore=/web/.env", "web/x=0"]);
        world.catch_up(0).unwrap();
        add(&mut world, 1, &["web/x=1", "web/.env=secret"]);
        world.catch_up(1).unwrap();
        assert!(!world.kept.contains(&b"secret"[..]), "seed {seed}");
    }
}

/// The folder of the second user cannot make room yet. Its user changes the rules while it still has its
/// old name, where they decided about the `.env` until then.
#[test]
#[ignore = "it stays ignored until its user moves it, because it is noted before the folder has its new name"]
fn what_is_not_forbidden_any_more_before_its_folder_makes_room_is_sent() {
    for seed in 0..32 {
        let mut world = world(seed);
        add(&mut world, 0, &[".gitignore=/web/.env"]);
        sync(&mut world);
        add(&mut world, 0, &["web/x=0"]);
        world.catch_up(0).unwrap();
        add(&mut world, 1, &["web/x=1", "web/.env=mine"]);
        world.sync_all(1, Some(Fault::NamesFail)).unwrap();
        assert!(world.disks[1].get("web/.env").is_some());
        add(&mut world, 1, &[".gitignore=other"]);
        world.sync_all(1, Some(Fault::NamesFail)).unwrap();
        sync(&mut world);
        assert!(on_server(&world).contains("web (conflict)/x=1"));
        assert!(on_server(&world).contains("web (conflict)/.env=mine"));
    }
}

/// Another device deleted the rules, so the `.env` stays ignored without them. Then its user saves it
/// as a new file, or makes the folder again in which it is, also if the others have deleted that.
#[test]
fn what_stays_ignored_does_so_when_it_is_made_again() {
    let cases = ["saved", "folder", "deleted folder"];
    let mut sent = [0; 3];
    for (case, seed) in with_seeds([0, 1, 2]) {
        let mut world = world(seed);
        add(&mut world, 0, &[".gitignore=.env", "web/x=0"]);
        sync(&mut world);
        add(&mut world, 1, &["web/.env=old"]);
        world.catch_up(1).unwrap();
        world.disks[0].remove(".gitignore");
        if case == 2 {
            remove(&mut world.disks[0], "web");
        }
        sync(&mut world);
        assert!(!world.kept.contains(&b"old"[..]));
        remove(&mut world.disks[1], ["web/.env", "web", "web"][case]);
        add(&mut world, 1, &["web/x=0", "web/.env=secret"]);
        sync(&mut world);
        assert!(world.disks[1].has(b"secret"));
        sent[case] += usize::from(world.kept.contains(&b"secret"[..]));
    }
    assert_eq!(sent, [0; 3], "sent in so many of 32 for {cases:?}");
}

/// A change of the user that the simulator knows about.
fn act(world: &mut World, device: usize, change: impl FnOnce(&mut Disk, &mut Rand64)) {
    let mut changed = world.disks[device].clone();
    change(&mut changed, &mut world.rng);
    world.change_to(device, changed).unwrap();
}

/// The same, although it contradicts another user. The simulator checks how it ends as if it did not.
fn act_anyway(world: &mut World, device: usize, change: impl FnOnce(&mut Disk, &mut Rand64)) {
    world.users.may_contradict = true;
    act(world, device, change);
    (world.users.may_contradict, world.users.contradicted) = (false, false);
    world.users.disputed.clear();
}

/// The second user moves the folder `a` to `.git`, and the old `.git` to `a`, where a new rule matches. The
/// first one has deleted `a` and has a folder with the name of the rules. So the folder in `.git` gets a new id,
/// and the rules get a conflict name. What was planned before the new id must not say that `b` stays ignored.
#[test]
fn nothing_stays_ignored_because_of_a_plan_from_before_a_new_id() {
    for seed in 0..32 {
        let mut world = world(seed);
        add(&mut world, 0, &["a/"]);
        sync(&mut world);
        add(&mut world, 1, &[".git/b=1"]);
        world.disks[1].swap("a", ".git");
        add(&mut world, 1, &[".cloudignore=a\n!.cloudignore\n"]);
        world.disks[0].remove("a");
        add(&mut world, 0, &[".cloudignore/"]);
        sync(&mut world);
        world.disks[1].relocate("a", "c");
        sync(&mut world);
        assert!(on_server(&world).contains("c/b=1"), "seed {seed}");
    }
}

/// A folder is out of the sync, and nobody has heard yet that it is deleted. Then its user puts it into a new
/// folder with the name of a file, and that file into it. All of that is sent at once, with a new id for the
/// first folder.
#[test]
fn what_is_in_a_folder_with_a_new_id_is_still_in_it() {
    for seed in 0..8 {
        let mut world = world(seed);
        world.users.have_rules = true;
        act(&mut world, 0, |disk, rng| {
            disk.create("a".into(), Some(b"1".into()), rng);
            disk.create("d".into(), None, rng);
        });
        world.settle().unwrap();
        act(&mut world, 0, |disk, rng| {
            disk.create(".git".into(), None, rng);
            disk.relocate("d", ".git/d");
        });
        world.devices[0].scan(&world.disks[0]).unwrap();
        world.step(0, Some(Fault::RequestLost)).unwrap();
        act(&mut world, 0, |disk, rng| {
            disk.relocate("a", "b");
            disk.create("a".into(), None, rng);
            disk.relocate(".git/d", "a/d");
            disk.relocate("b", "a/d/b");
        });
        assert_eq!(world.settle(), Ok(()), "seed {seed}");
        assert!(on_server(&world).contains("a/d/b=1"));
    }
}

/// A folder is on a detour when its user puts it where it is ignored. When it is not ignored any more, it may
/// have its own name again.
#[test]
fn what_was_on_a_detour_when_it_left_the_sync_may_have_its_own_name_back() {
    for seed in 0..8 {
        let mut world = world(seed);
        (world.users.have_rules, world.users.may_contradict) = (true, true);
        act(&mut world, 0, |disk, rng| {
            disk.create("a".into(), None, rng);
            disk.create("b".into(), None, rng);
        });
        world.settle().unwrap();
        act(&mut world, 0, |disk, _| disk.swap("a", "b"));
        world.catch_up(0).unwrap();
        world.devices[1].scan(&world.disks[1]).unwrap();
        world.pull(1, None).unwrap();
        world.sync_one(1).unwrap();
        let detour = on_disk(&world, 1)
            .into_iter()
            .find(|path| path.starts_with(DETOUR));
        let detour = detour.unwrap().trim_end_matches('/').to_string();
        act(&mut world, 1, |disk, rng| {
            disk.create(".git".into(), None, rng);
            disk.relocate(&detour, &format!(".git/{detour}"));
        });
        assert_eq!(world.settle(), Ok(()), "seed {seed}");
        act(&mut world, 1, |disk, _| disk.relocate(".git", "x"));
        assert_eq!(world.settle(), Ok(()), "seed {seed}");
        let is_own = ["x/a/", "x/b/"].map(|path| on_server(&world).contains(path));
        assert!(is_own.contains(&true), "seed {seed}");
    }
}

/// Something that stays ignored makes room, but the device is killed before it has noted that. Then its user
/// saves something new in the old place, which may be the same file for the device.
#[test]
fn what_is_new_where_something_has_just_made_room_may_stay_ignored() {
    for seed in 0..32 {
        let mut world = world(seed);
        add(&mut world, 0, &[".gitignore=x", "d/"]);
        sync(&mut world);
        add(&mut world, 1, &["d/x=old"]);
        world.catch_up(1).unwrap();
        world.disks[0].remove(".gitignore");
        sync(&mut world);
        add(&mut world, 0, &["d/x=shared"]);
        world.catch_up(0).unwrap();
        world.devices[1].scan(&world.disks[1]).unwrap();
        world.pull(1, None).unwrap();
        let World {
            rng,
            server,
            devices,
            disks,
            kept,
            ..
        } = &mut world;
        let killed = Some(Fault::Killed);
        devices[1]
            .sync_one(&mut disks[1], server, kept, rng, killed)
            .unwrap();
        assert!(disks[1].get("d/x (conflict)").is_some());
        add(&mut world, 1, &["d/x=new"]);
        world.devices[1].restart(&mut world.disks[1]).unwrap();
        world.disks[0].relocate("d/x", "d/y");
        world.catch_up(0).unwrap();
        world.users.contradicted = true;
        assert_eq!(world.settle(), Ok(()), "seed {seed}");
        assert!(world.disks[1].has(b"new"));
    }
}

/// The second user makes the folder `d` again, and then puts it where it is ignored. The first device hears of
/// that later. Its `d` is only left because of what is ignored in it, so it goes when its user takes that out.
#[test]
fn a_folder_that_others_took_out_of_the_sync_goes_with_what_is_ignored_in_it() {
    for seed in 0..8 {
        let mut world = world(seed);
        world.users.have_rules = true;
        act(&mut world, 0, |disk, rng| {
            disk.create(".gitignore".into(), Some(b"x".into()), rng);
            disk.create("d".into(), None, rng);
        });
        world.settle().unwrap();
        act(&mut world, 0, |disk, rng| {
            disk.create("d/x".into(), Some(b"1".into()), rng);
        });
        world.settle().unwrap();
        act(&mut world, 1, |disk, rng| {
            disk.remove("d");
            disk.create("d".into(), None, rng);
        });
        world.catch_up(1).unwrap();
        world.pull(0, None).unwrap();
        act(&mut world, 1, |disk, rng| {
            disk.create(".git".into(), None, rng);
            disk.relocate("d", ".git/d");
        });
        world.catch_up(1).unwrap();
        world.sync_one(0).unwrap();
        world.catch_up(0).unwrap();
        act(&mut world, 0, |disk, _| disk.relocate("d/x", "y"));
        assert_eq!(world.settle(), Ok(()), "seed {seed}");
        assert_eq!(on_server(&world), paths(&[".gitignore=x", "y=1"]));
    }
}

/// A user puts a conflict copy where it is ignored, and deletes it there. The conflict is still there, so the
/// device makes the same copy again. That has the id of the first one, but nothing forbids to send it.
#[test]
fn a_copy_that_is_made_again_after_it_was_ignored_is_sent() {
    for seed in 0..8 {
        let mut world = world(seed);
        add(&mut world, 0, &["a=0"]);
        sync(&mut world);
        add(&mut world, 0, &["a=1"]);
        world.catch_up(0).unwrap();
        add(&mut world, 1, &["a=2"]);
        world.devices[1].scan(&world.disks[1]).unwrap();
        world.pull(1, None).unwrap();
        world.sync_one(1).unwrap();
        world.disks[1].create(".git".into(), None, &mut world.rng);
        world.disks[1].relocate("a (conflict)", ".git/b");
        world.sync_one(1).unwrap();
        assert!(world.disks[1].remove(".git/b").is_some());
        while world.sync_one(1).unwrap() {}
        sync(&mut world);
        assert_eq!(on_server(&world), paths(&["a=1", "a (conflict)=2"]));
    }
}

/// The `x` stays ignored without a rule. Its user puts it into `.git`, and later that folder in the place of
/// `a`, which goes to where nobody looks. For the device that is `a`, made again, so `x` stays ignored in there
/// too.
#[test]
fn what_is_back_in_a_folder_that_was_made_again_may_stay_ignored() {
    for seed in 0..32 {
        let mut world = world(seed);
        add(&mut world, 0, &[".gitignore=x", "a/y=0"]);
        sync(&mut world);
        add(&mut world, 1, &["a/x=1"]);
        world.catch_up(1).unwrap();
        world.disks[0].remove(".gitignore");
        sync(&mut world);
        add(&mut world, 1, &[".git/"]);
        world.disks[1].relocate("a/x", ".git/x");
        sync(&mut world);
        world.disks[1].relocate("a", "old");
        world.disks[1].relocate(".git", "a");
        add(&mut world, 1, &[".git/"]);
        world.disks[1].relocate("old", ".git/old");
        sync(&mut world);
        world.users.contradicted = true;
        assert_eq!(world.settle(), Ok(()), "seed {seed}");
        assert!(world.disks[1].get("a/x").is_some());
        assert!(!world.kept.contains(&b"1"[..]), "seed {seed}");
    }
}

/// The `c` in `x` is ignored until its user allows it. Just then another one puts another `c` there, so it
/// makes room. Then its user puts all of that where nobody looks, and it gets a new id under its new name. The
/// simulator has to notice if something had no reason to make room, or gets such a name only then.
#[test]
fn what_made_room_may_leave_the_sync_under_its_new_name() {
    let wrong = [
        None,
        Some(("d/y", "d/y (conflict)", true)),
        Some(("d/c (conflict)", "d/c (conflict 2)", false)),
    ];
    for (wrong, seed) in with_seeds(wrong) {
        let mut world = world(seed);
        world.users.have_rules = true;
        act(&mut world, 0, |disk, rng| {
            for path in ["c", "x", "x/y"] {
                disk.create(path.into(), None, rng);
            }
        });
        world.settle().unwrap();
        act(&mut world, 0, |disk, rng| {
            disk.create(".gitignore".into(), Some(b"x/".into()), rng);
        });
        world.settle().unwrap();
        act(&mut world, 1, |disk, rng| {
            disk.create("x/c".into(), None, rng);
        });
        // Nothing is sent, so otherwise the first user would not hear of it.
        world.catch_up(1).unwrap();
        world.settle().unwrap();
        act(&mut world, 0, |disk, _| disk.relocate("x", "d"));
        world.settle().unwrap();
        act(&mut world, 0, |disk, _| disk.relocate("c", "d/c"));
        world.catch_up(0).unwrap();
        act_anyway(&mut world, 1, |disk, rng| disk.write_rule("x/\n!c", rng));
        world.catch_up(1).unwrap();
        assert!(world.server.paths().contains_key("d/c (conflict)"));
        if let Some((from, to, is_sent)) = wrong {
            world.disks[1].relocate(from, to);
            if is_sent {
                world.catch_up(1).unwrap();
            }
        }
        act(&mut world, 1, |disk, rng| {
            disk.create(".git".into(), None, rng);
            disk.relocate("d", ".git/d");
        });
        let result = world.settle();
        if wrong.is_some() {
            assert!(result.is_err_and(|violation| violation.contains("differ")));
        } else {
            assert_eq!(result, Ok(()), "seed {seed}");
        }
    }
}

/// The first user puts `a` where it is ignored and makes a new one. The old one comes back, because the other
/// user allows something in it, so the new one makes room. Then the first user deletes the old one. The new one
/// keeps its name.
#[test]
fn what_made_room_for_a_folder_that_came_back_keeps_its_new_name() {
    for seed in 0..8 {
        let mut world = world(seed);
        world.users.have_rules = true;
        act(&mut world, 1, |disk, rng| disk.write_rule("c", rng));
        world.settle().unwrap();
        for path in ["a", "a/c"] {
            act(&mut world, 1, |disk, rng| {
                disk.create(path.into(), None, rng);
            });
        }
        for device in [1, 0] {
            world.catch_up(device).unwrap();
        }
        act(&mut world, 1, |disk, rng| disk.write_rule("x", rng));
        world.catch_up(1).unwrap();
        act_anyway(&mut world, 0, |disk, rng| {
            disk.create(".git".into(), None, rng);
            disk.relocate("a", ".git/a");
            disk.create("a".into(), None, rng);
        });
        world.catch_up(0).unwrap();
        act(&mut world, 0, |disk, _| {
            disk.remove("a/c");
            disk.remove("a");
        });
        assert_eq!(world.settle(), Ok(()), "seed {seed}");
        assert_eq!(on_server(&world), paths(&[".gitignore=x", "a (conflict)/"]));
    }
}

/// The first user deletes `a`. The other one has just allowed something deep in it, so it comes back. Then the
/// first user deletes only what is in `a`, which stays.
#[test]
fn a_folder_that_came_back_stays_without_the_reason() {
    for seed in 0..8 {
        let mut world = world(seed);
        world.users.have_rules = true;
        act(&mut world, 0, |disk, rng| {
            disk.create(".gitignore".into(), Some(b"x".into()), rng);
            for path in ["a", "a/b"] {
                disk.create(path.into(), None, rng);
            }
        });
        world.settle().unwrap();
        act(&mut world, 1, |disk, rng| {
            disk.create("a/b/x".into(), None, rng);
        });
        // Nothing is sent, so otherwise the first user would not hear of it.
        world.catch_up(1).unwrap();
        world.settle().unwrap();
        act(&mut world, 1, |disk, rng| disk.write_rule("y", rng));
        world.catch_up(1).unwrap();
        act(&mut world, 0, |disk, _| remove(disk, "a"));
        world.catch_up(0).unwrap();
        act(&mut world, 0, |disk, _| remove(disk, "a/b"));
        assert_eq!(world.settle(), Ok(()), "seed {seed}");
        assert_eq!(on_server(&world), paths(&[".gitignore=y", "a/"]));
    }
}

/// The second user makes a file one with rules and then moves it into a folder that only these leave out. The
/// device already knows by then that the first one has changed the file, and cannot say whose change it was. So
/// the folder stays ignored, and both versions stay. The simulator has to notice if one does not.
#[test]
fn rules_that_go_where_they_forbid_everything_stay_in_both_versions() {
    let wrong = [
        None,
        Some((0, ".gitignore", None)),
        Some((0, ".gitignore", Some("z"))),
        Some((1, "b/x", None)),
    ];
    for (wrong, seed) in with_seeds(wrong) {
        let mut world = world(seed);
        world.users.have_rules = true;
        act(&mut world, 0, |disk, rng| {
            disk.create("a".into(), Some(b"b/".into()), rng);
        });
        world.settle().unwrap();
        act(&mut world, 1, |disk, rng| {
            disk.create("b".into(), None, rng);
            disk.relocate("a", ".gitignore");
        });
        world.catch_up(1).unwrap();
        act(&mut world, 0, |disk, _| {
            let id = disk.get("a").unwrap().id;
            let bytes = Some(b"new".into());
            disk.put("a".into(), Entry { id, bytes });
        });
        world.catch_up(0).unwrap();
        world.devices[1].scan(&world.disks[1]).unwrap();
        act(&mut world, 1, |disk, _| disk.relocate(".gitignore", "b/x"));
        world.pull(1, None).unwrap();
        world.step(1, None).unwrap();
        for device in [1, 0] {
            world.catch_up(device).unwrap();
        }
        if let Some((device, path, new)) = wrong {
            let disk = &mut world.disks[device];
            match new {
                Some(new) => disk.relocate(path, new),
                None => drop(disk.remove(path)),
            }
            assert!(world.settle().is_err(), "seed {seed}");
            continue;
        }
        assert_eq!(world.settle(), Ok(()), "seed {seed}");
        assert_eq!(on_server(&world), paths(&[".gitignore=new"]));
        let expected = paths(&[".gitignore=new", "b/", "b/x=b/"]);
        assert_eq!(on_disk(&world, 1), expected);
    }
}
