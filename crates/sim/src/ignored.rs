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
fn add(world: &mut World, device: usize, entries: &[&str]) {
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

fn remove(disk: &mut Disk, folder: &str) {
    let paths: Vec<_> = disk.iter().map(|(path, _)| path.to_string()).collect();
    let within = format!("{folder}/");
    for path in paths {
        if path == folder || path.starts_with(&within) {
            disk.remove(&path);
        }
    }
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
fn with_seeds<T: Copy, const N: usize>(cases: [T; N]) -> impl Iterator<Item = (T, u128)> {
    let cases = cases.into_iter();
    cases.flat_map(|case| (0..32).map(move |seed| (case, seed)))
}

type Paths = BTreeSet<String>;

fn entry(path: &str, bytes: Option<&[u8]>) -> String {
    match bytes {
        Some(bytes) => format!("{path}={}", String::from_utf8_lossy(bytes)),
        None => format!("{path}/"),
    }
}

fn on_disk(world: &World, device: usize) -> Paths {
    let entries = world.disks[device].iter();
    entries
        .map(|(path, it)| entry(path, it.bytes.as_deref()))
        .collect()
}

fn on_server(world: &World) -> Paths {
    let paths = world.server.paths();
    let entries = paths.iter().map(|(path, bytes)| entry(path, *bytes));
    entries.collect()
}

fn paths(paths: &[&str]) -> Paths {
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
    let rules = [".gitignore=*.log\nout/\n", ".cloudignore=*.log\nout/\n"];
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
                world.devices[1].restart(&world.disks[1]).unwrap();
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
