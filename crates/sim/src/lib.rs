//! Simulator: runs engines against an in-memory server and file system with random faults.

mod device;
mod disk;
#[cfg(test)]
mod ignored;
mod server;
mod users;

use std::{
    collections::{BTreeMap, BTreeSet},
    iter,
    sync::mpsc::{self, RecvTimeoutError},
    thread,
    time::Duration,
};

use device::Device;
use disk::Disk;
use engine::{Aside, FileId, Op, Synced, Tree};
use oorandom::Rand64;
use server::{Fault, Server};
use users::Users;

type Ids = BTreeSet<FileId>;
/// What the last synced, remote and local trees should become without what is ignored and the copies
/// of some files, or what has to get out of the way first.
pub type Merge = fn(&mut Synced, &Tree, &Tree, &Ids, &Ids) -> Result<Tree, Vec<Aside>>;
/// How the first tree becomes the second one.
pub type Plan = fn(&Tree, &Tree) -> Vec<Op>;

/// The engine under test.
#[derive(Clone, Copy)]
pub struct Engine {
    pub merge: Merge,
    pub plan: Plan,
}

impl Default for Engine {
    fn default() -> Self {
        Self {
            merge: engine::merge,
            plan: engine::plan,
        }
    }
}

/// A history takes milliseconds at most, so this is a hang even on a busy machine.
const HANG: Duration = Duration::from_secs(10);
/// The most that one file can need: an edit, a detour and the move to its place.
const OPERATIONS_PER_FILE: usize = 3;
/// What the name starts with that the engine gives a file for a moment to make room.
const DETOUR: &str = ".cloud-";
const FAULTS: [Fault; 6] = [
    Fault::RequestLost,
    Fault::RequestLate,
    Fault::AnswerLost,
    Fault::AnswerLate,
    Fault::DiskFull,
    Fault::Killed,
];

/// Runs the history of `seed` and describes the first violation. The history has its own thread,
/// so that a panic or an endless loop in the engine is reported with its seed as well.
pub fn check(seed: u64, engine: Engine) -> Result<(), String> {
    let (sender, receiver) = mpsc::channel();
    thread::spawn(move || sender.send(history(seed, engine)));
    match receiver.recv_timeout(HANG) {
        Ok(result) => result,
        Err(RecvTimeoutError::Disconnected) => Err("panicked".into()),
        Err(RecvTimeoutError::Timeout) => Err("hangs".into()),
    }
    .map_err(|violation| format!("seed {seed}: {violation}"))
}

fn history(seed: u64, engine: Engine) -> Result<(), String> {
    let mut rng = Rand64::new(seed.into());
    let devices = rng.rand_range(1..4) as usize;
    let events = rng.rand_range(1..100 * devices as u64);
    let mut world = World::new(engine, devices, rng);
    world.users.may_contradict = world.rng.rand_range(0..2) == 0;
    // Odd seeds have faults. They have a generator of their own, so that the history of an even seed
    // does not depend on them.
    let may_fail = seed % 2 == 1;
    let mut faults = Rand64::new(!u128::from(seed));
    for _ in 0..events {
        let device = world.rng.rand_range(0..devices as u64) as usize;
        let mut fault = None;
        if may_fail {
            fault = FAULTS.get(faults.rand_range(0..12) as usize).copied();
            if faults.rand_range(0..10) == 0 {
                world.deliver_late()?;
            }
        }
        match world.rng.rand_range(0..20) {
            0 => world.settle()?,
            1 => {
                world.catch_up(device)?;
            }
            2 | 3 => world.devices[device].scan(&world.disks[device])?,
            4 => world.pull(device, fault)?,
            5..10 => {
                world.step(device, fault)?;
            }
            _ => world.change(device),
        }
    }
    world.settle()
}

/// Every device has its own disk and user.
struct World {
    rng: Rand64,
    server: Server,
    devices: Vec<Device>,
    disks: Vec<Disk>,
    users: Users,
    /// All bytes the server ever accepted.
    kept: BTreeSet<Vec<u8>>,
}

impl World {
    fn new(engine: Engine, devices: usize, rng: Rand64) -> Self {
        Self {
            rng,
            server: Server::default(),
            devices: (0..devices).map(|id| Device::new(id, engine)).collect(),
            disks: vec![Disk::default(); devices],
            users: Users::new(devices),
            kept: BTreeSet::new(),
        }
    }

    fn change(&mut self, device: usize) {
        let disk = &mut self.disks[device];
        let mut changed = disk.clone();
        changed.change(&mut self.rng);
        if self.users.change(device, &disk.items(), &changed.items()) {
            *disk = changed;
        }
    }

    fn pull(&mut self, device: usize, fault: Option<Fault>) -> Result<(), String> {
        self.devices[device].pull(&mut self.server, &mut self.kept, fault)
    }

    fn sync_one(&mut self, device: usize) -> Result<bool, String> {
        self.step(device, None)
    }

    fn step(&mut self, device: usize, fault: Option<Fault>) -> Result<bool, String> {
        let is_done = self.devices[device].sync_one(
            &mut self.disks[device],
            &mut self.server,
            &mut self.kept,
            &mut self.rng,
            fault,
        )?;
        if fault == Some(Fault::Killed) {
            // The user goes on while nothing runs.
            for _ in 0..self.rng.rand_range(0..4) {
                self.change(device);
            }
            self.devices[device].restart(&self.disks[device])?;
        }
        Ok(is_done)
    }

    /// A message arrives after others that were sent later.
    fn deliver_late(&mut self) -> Result<(), String> {
        let answer = self.server.deliver_late(&mut self.kept, &mut self.rng)?;
        answer.map_or(Ok(()), |answer| {
            self.devices[answer.device].receive(&answer)
        })
    }

    /// One device syncs until it has nothing left to do. Returns how many operations it did.
    fn catch_up(&mut self, device: usize) -> Result<usize, String> {
        self.devices[device].scan(&self.disks[device])?;
        self.pull(device, None)?;
        let files = self.disks[device].iter().count() + self.server.paths().len();
        let mut operations = 0;
        while self.sync_one(device)? {
            operations += 1;
            if operations > OPERATIONS_PER_FILE * files {
                return Err(format!("no end after {operations} operations"));
            }
        }
        self.users.synced(device);
        Ok(operations)
    }

    /// All users pause and everything is synced. Then every disk and the server must have
    /// exactly what the users want, and the server still every byte it ever accepted. If the users
    /// contradicted each other, all must have the same, with the latest version of every user.
    fn settle(&mut self) -> Result<(), String> {
        // In the first round everything gets to the server, in the second one to all devices.
        let mut rounds = 0;
        loop {
            let mut operations = 0;
            for device in 0..self.devices.len() {
                operations += self.catch_up(device)?;
            }
            if operations == 0 {
                break;
            }
            rounds += 1;
            if rounds > 2 {
                return Err(format!("no end, {operations} operations in round {rounds}"));
            }
        }
        // Nobody waits for these any more, so nothing below may notice them.
        while self.server.has_late() {
            self.deliver_late()?;
        }
        // Before anything else, because after a conflict all devices can agree on such a name.
        let mut entries = self.disks.iter().flat_map(Disk::iter);
        if let Some((path, _)) = entries.find(|(path, _)| path.contains(DETOUR)) {
            return Err(format!("{path:?} has the name of a detour"));
        }
        let first = self.disks[0].items();
        let on_disk: BTreeSet<_> = first.values().flat_map(|item| &item.bytes).collect();
        if let Some(bytes) = self
            .users
            .latest
            .iter()
            .find(|bytes| !on_disk.contains(bytes))
        {
            return Err(format!("lost {bytes:?}, which nobody replaced or deleted"));
        }
        if std::mem::take(&mut self.users.contradicted) {
            // How a conflict ends is up to the engine, but all devices have to agree on it.
            self.users.wanted = first;
        }
        for (device, disk) in self.disks.iter().enumerate() {
            let (items, wanted) = (disk.items(), &self.users.wanted);
            if items != *wanted {
                return Err(format!(
                    "differ: disk {device} has {items:?}, users want {wanted:?}"
                ));
            }
        }
        let on_disk: BTreeMap<_, _> = self.disks[0]
            .iter()
            .map(|(path, entry)| (path.to_string(), entry.bytes.as_deref()))
            .collect();
        let on_server = self.server.paths();
        if on_disk != on_server {
            return Err(format!("differ: disk {on_disk:?}, server {on_server:?}"));
        }
        let is_lost = |bytes: &&Vec<u8>| self.server.read(server::hash(bytes)) != Some(bytes);
        match self.kept.iter().find(is_lost) {
            Some(bytes) => Err(format!("lost {bytes:?}")),
            None => Ok(()),
        }
    }
}

/// Where `id` is in `tree`, from the root.
fn path(tree: &Tree, id: FileId) -> String {
    let mut names: Vec<_> = iter::successors(tree.get(id), |node| tree.get(node.parent))
        .map(|node| &*node.name)
        .collect();
    names.reverse();
    names.join("/")
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::{disk::Entry, *};

    /// Changes the disk of the first device, which its user may always do here.
    fn change(world: &mut World, change: impl Fn(&mut Disk, &mut Rand64)) {
        let old = world.disks[0].items();
        change(&mut world.disks[0], &mut world.rng);
        assert!(world.users.change(0, &old, &world.disks[0].items()));
    }

    /// The first version was sent, but there was no pause before the second one replaced it.
    #[test]
    fn catches_the_loss_of_a_version_sent_between_two_pauses() {
        let mut world = World::new(Engine::default(), 1, Rand64::new(0));
        for _ in 0..2 {
            change(&mut world, |disk, rng| disk.write("a".into(), rng));
            world.devices[0].scan(&world.disks[0]).unwrap();
            assert_eq!(world.sync_one(0), Ok(true));
        }
        world.settle().unwrap();

        // An empty server gets the second version again, but never had the first.
        world.server = Server::default();
        world.devices[0] = Device::new(0, Engine::default());
        let result = world.settle();
        assert!(result.is_err_and(|violation| violation.contains("lost")));
    }

    /// The first user deletes the folder `a` and creates `b`. Before that arrives, but after the
    /// last scan, the second one puts something in the way.
    #[test]
    fn a_download_does_not_touch_what_is_new_on_the_disk() {
        for (new, stays) in [("a/new", "a"), ("b", "b")] {
            let mut world = World::new(Engine::default(), 2, Rand64::new(0));
            change(&mut world, |disk, rng| disk.create("a".into(), None, rng));
            world.settle().unwrap();
            change(&mut world, |disk, rng| {
                disk.remove("a");
                disk.create("b".into(), Some(b"first".into()), rng);
            });
            world.catch_up(0).unwrap();
            world.pull(1, None).unwrap();
            world.disks[1].create(new.into(), Some(b"second".into()), &mut world.rng);
            let before = [new, stays].map(|path| world.disks[1].get(path).cloned().unwrap());
            while world.sync_one(1).unwrap() {}
            for entry in before {
                // It may have a new name, because the other user took this one first.
                assert!(world.disks[1].iter().any(|(_, now)| *now == entry));
            }
        }
    }

    /// What two users do at the same time, as `path=bytes` or `path/` for a folder: what both start
    /// with, the change of the one who syncs first, that of the other one, and the outcome. This is
    /// the table in DECISIONS.md.
    #[test]
    fn conflicts_keep_both_versions() {
        type Change = fn(&mut Disk, &mut Rand64);
        fn put(disk: &mut Disk, path: &str, bytes: &str, rng: &mut Rand64) {
            match disk.get(path).map(|entry| entry.id) {
                Some(id) => {
                    let bytes = Some(bytes.into());
                    disk.put(path.into(), Entry { id, bytes });
                }
                None => disk.create(path.into(), Some(bytes.into()), rng),
            }
        }
        let edit_first: Change = |disk, rng| put(disk, "a", "1", rng);
        let edit_second: Change = |disk, rng| put(disk, "a", "2", rng);
        let delete: Change = |disk, _| drop(disk.remove("a"));
        let move_away: Change = |disk, _| disk.relocate("a", "b");
        let delete_folder: Change = |disk, _| {
            for path in ["d/s/x", "d/s", "d/y", "d"] {
                disk.remove(path);
            }
        };
        let folder = "d/ d/s/ d/s/x=0 d/y=0";
        let cases: [(&str, &str, Change, Change, &str); 19] = [
            (
                "edit, edit",
                "a=0",
                edit_first,
                edit_second,
                "a=1 a_(conflict)=2",
            ),
            ("edit, delete", "a=0", edit_first, delete, "a=1"),
            ("delete, edit", "a=0", delete, edit_second, "a=2"),
            (
                "move, move",
                "a=0",
                move_away,
                |disk, _| disk.relocate("a", "c"),
                "b=0",
            ),
            ("move, delete", "a=0", move_away, delete, "b=0"),
            ("delete, move", "a=0", delete, move_away, "b=0"),
            (
                "move and edit, edit",
                "a=0",
                |disk, rng| {
                    put(disk, "a", "1", rng);
                    disk.relocate("a", "b");
                },
                edit_second,
                "a_(conflict)=2 b=1",
            ),
            (
                "edit, move and edit",
                "a=0",
                edit_first,
                |disk, rng| {
                    put(disk, "a", "2", rng);
                    disk.relocate("a", "b");
                },
                "b=1 b_(conflict)=2",
            ),
            (
                "the second conflict in a row",
                "a.txt=0 a_(conflict).txt=9",
                |disk, rng| put(disk, "a.txt", "1", rng),
                |disk, rng| put(disk, "a.txt", "2", rng),
                "a_(conflict_2).txt=2 a_(conflict).txt=9 a.txt=1",
            ),
            (
                "each folder into the other one",
                "a/ b/ a/x=0 b/y=0",
                |disk, _| disk.relocate("a", "b/a"),
                |disk, _| disk.relocate("b", "a/b"),
                "b/ b/a/ b/a/x=0 b/y=0",
            ),
            (
                "create, create",
                "",
                edit_first,
                edit_second,
                "a=1 a_(conflict)=2",
            ),
            (
                "create, move there",
                "a=0",
                |disk, rng| put(disk, "b", "1", rng),
                move_away,
                "b=1 b_(conflict)=0",
            ),
            (
                "create folder, create folder",
                "",
                |disk, rng| {
                    disk.create("v1.2".into(), None, rng);
                    put(disk, "v1.2/x", "1", rng);
                },
                |disk, rng| {
                    disk.create("v1.2".into(), None, rng);
                    put(disk, "v1.2/x", "2", rng);
                },
                "v1.2/ v1.2/x=1 v1.2_(conflict)/ v1.2_(conflict)/x=2",
            ),
            (
                "delete folder, create in it",
                folder,
                delete_folder,
                |disk, rng| put(disk, "d/s/new", "2", rng),
                "d/ d/s/ d/s/new=2",
            ),
            (
                "edit in folder, delete folder",
                folder,
                |disk, rng| put(disk, "d/s/x", "1", rng),
                delete_folder,
                "d/ d/s/ d/s/x=1",
            ),
            (
                "move folder, delete folder",
                folder,
                |disk, _| disk.relocate("d", "e"),
                delete_folder,
                "e/ e/s/ e/s/x=0 e/y=0",
            ),
            (
                "delete folder, move folder",
                folder,
                delete_folder,
                |disk, _| disk.relocate("d", "e"),
                "e/ e/s/ e/s/x=0 e/y=0",
            ),
            (
                "move folder out, delete the one above",
                folder,
                |disk, _| disk.relocate("d/s", "s"),
                delete_folder,
                "s/ s/x=0",
            ),
            (
                "delete folder, move the one in it out",
                folder,
                delete_folder,
                |disk, _| disk.relocate("d/s", "s"),
                "s/ s/x=0",
            ),
        ];
        for (name, start, first, second, outcome) in cases {
            let mut world = World::new(Engine::default(), 3, Rand64::new(0));
            change(&mut world, |disk, rng| {
                for entry in start.split_terminator(' ') {
                    let entry = entry.replace('_', " ");
                    match entry.split_once('=') {
                        Some((path, bytes)) => put(disk, path, bytes, rng),
                        None => disk.create(entry.trim_end_matches('/').into(), None, rng),
                    }
                }
            });
            world.settle().unwrap();
            for (device, change) in [first, second].into_iter().enumerate() {
                let old = world.disks[device].items();
                change(&mut world.disks[device], &mut world.rng);
                world.users.record(&old, &world.disks[device].items());
            }
            world.users.contradicted = true;
            assert_eq!(world.settle(), Ok(()), "{name}");
            let entries = world.disks[0].iter().map(|(path, entry)| {
                let path = path.replace(' ', "_");
                match &entry.bytes {
                    Some(bytes) => format!("{path}={}", String::from_utf8_lossy(bytes)),
                    None => format!("{path}/"),
                }
            });
            let outcome = outcome.split(' ').map(String::from);
            assert_eq!(
                entries.collect::<BTreeSet<_>>(),
                outcome.collect(),
                "{name}"
            );
        }
    }

    /// Since the last scan, the user took the name that the conflict copy or the renamed file should
    /// get, or moved the file itself away.
    #[test]
    fn getting_out_of_the_way_does_not_touch_what_is_new_on_the_disk() {
        type Change = fn(&mut Disk, &mut Rand64);
        let take_name: Change =
            |disk, rng| disk.create("a (conflict)".into(), Some(b"new".into()), rng);
        let move_away: Change = |disk, _| disk.relocate("a", "new");
        for (is_same_file, new) in [
            (true, take_name),
            (true, move_away),
            (false, take_name),
            (false, move_away),
        ] {
            let mut world = World::new(Engine::default(), 2, Rand64::new(0));
            let mut id = FileId(1);
            for (device, bytes) in ["first", "second"].into_iter().enumerate() {
                let bytes = Some(bytes.into());
                world.disks[device].put("a".into(), Entry { id, bytes });
                if !is_same_file {
                    id = FileId(2);
                }
            }
            world.catch_up(0).unwrap();
            world.devices[1].scan(&world.disks[1]).unwrap();
            world.pull(1, None).unwrap();
            new(&mut world.disks[1], &mut world.rng);
            let before = world.disks[1].clone();
            world.sync_one(1).unwrap();
            assert!(world.disks[1].iter().eq(before.iter()));
            world.catch_up(1).unwrap();
            assert!(world.disks[1].has(b"first") && world.disks[1].has(b"second"));
        }
    }

    /// All devices agree on it and no byte is lost, so no other check notices.
    #[test]
    fn catches_the_name_of_a_detour() {
        let mut world = World::new(Engine::default(), 2, Rand64::new(0));
        change(&mut world, |disk, rng| {
            disk.create("a".into(), None, rng);
            disk.create(format!("a/{DETOUR}1"), None, rng);
        });
        let result = world.settle();
        assert!(result.is_err_and(|violation| violation.contains("detour")));
    }

    /// The first user swaps the names of two files. The first one has to make room for the other.
    fn world_with_swapped_files(seed: u32) -> World {
        let mut world = World::new(Engine::default(), 2, Rand64::new(seed.into()));
        change(&mut world, |disk, rng| {
            for (id, path) in [(1, "a"), (2, "b")] {
                let (id, bytes) = (FileId(id), Some(path.into()));
                disk.put(path.into(), Entry { id, bytes });
            }
            disk.create("d".into(), None, rng);
        });
        world.settle().unwrap();
        change(&mut world, |disk, _| disk.swap("a", "b"));
        world
    }

    /// Otherwise others could meet a file there, for as long as this device is offline.
    #[test]
    fn the_server_never_shows_a_detour() {
        let mut world = world_with_swapped_files(0);
        world.devices[0].scan(&world.disks[0]).unwrap();
        while world.sync_one(0).unwrap() {
            let paths = world.server.paths();
            assert!(paths.keys().eq(["a", "b", "d"]), "{paths:?}");
        }
    }

    /// The disk has to show it, because it cannot swap names at once. If both users change something
    /// at that moment, the file must not end up with the temporary name or lose a change.
    #[test]
    fn a_file_on_a_detour_does_not_lose_its_name() {
        /// The second one gets the path of the file on the detour.
        type Change = fn(&mut Disk, &str);
        let delete: Change = |disk, _| drop(disk.remove("b"));
        let edit: Change = |disk, path| {
            let (id, bytes) = (FileId(1), Some(b"edited".into()));
            disk.put(path.into(), Entry { id, bytes });
        };
        let delete_and_rename_other: Change = |disk, _| {
            disk.remove("b");
            disk.relocate("a", "c");
        };
        let swap_back: Change = |disk, _| disk.swap("a", "b");
        let move_into_folder: Change = |disk, path| disk.relocate(path, &format!("d/{path}"));
        fn edit_both(disk: &mut Disk, path: &str, user: &str) {
            for (id, path) in [(1, path), (2, "a")] {
                let bytes = Some(format!("{id} from {user}").into());
                let id = FileId(id);
                disk.put(path.into(), Entry { id, bytes });
            }
        }
        // After one step the file is on the detour, after two the other one has its old name.
        let cases: [(usize, Change, Change, &[&str]); 5] = [
            (1, delete, edit, &["a", "a (conflict)", "d"]),
            (1, delete_and_rename_other, edit, &["a", "c", "d"]),
            (
                2,
                delete_and_rename_other,
                edit,
                &["a (conflict)", "c", "d"],
            ),
            (1, swap_back, move_into_folder, &["b", "d", "d/a"]),
            // Both had the name `a` when they were edited.
            (
                2,
                |disk, _| edit_both(disk, "b", "first"),
                |disk, path| edit_both(disk, path, "second"),
                &["a", "a (conflict 2)", "a (conflict)", "b", "d"],
            ),
        ];
        // Whether the device uploads or downloads first depends on the seed.
        for ((steps, first, second, outcome), seed) in cases
            .into_iter()
            .flat_map(|case| (0..8).map(move |seed| (case, seed)))
        {
            let mut world = world_with_swapped_files(seed);
            world.catch_up(0).unwrap();
            world.pull(1, None).unwrap();
            for _ in 0..steps {
                world.sync_one(1).unwrap();
            }
            let detour = format!("{DETOUR}{:032x}", 1);
            assert!(world.disks[1].get(&detour).is_some());
            for (device, change) in [first, second].into_iter().enumerate() {
                let old = world.disks[device].items();
                change(&mut world.disks[device], &detour);
                world.users.record(&old, &world.disks[device].items());
            }
            world.users.contradicted = true;
            assert_eq!(world.settle(), Ok(()));
            let paths: Vec<_> = world.disks[0].iter().map(|(path, _)| path).collect();
            assert_eq!(paths, outcome);
        }
    }

    /// The user deletes the conflict copy while the original still has the same content. That one
    /// must not be replaced by the version of the other user before there is a copy again.
    #[test]
    fn a_download_needs_the_conflict_copy_to_be_there_still() {
        // Whether the device uploads the copy or replaces the original first depends on the seed.
        for seed in 0..8 {
            let mut world = World::new(Engine::default(), 2, Rand64::new(seed));
            change(&mut world, |disk, rng| disk.write("a".into(), rng));
            world.settle().unwrap();
            let id = world.disks[0].get("a").unwrap().id;
            for (device, bytes) in ["first", "second"].into_iter().enumerate() {
                let bytes = Some(bytes.into());
                world.disks[device].put("a".into(), Entry { id, bytes });
            }
            world.catch_up(0).unwrap();
            world.devices[1].scan(&world.disks[1]).unwrap();
            world.pull(1, None).unwrap();
            world.sync_one(1).unwrap();
            assert!(world.disks[1].remove("a (conflict)").is_some());
            world.sync_one(1).unwrap();
            world.catch_up(1).unwrap();
            assert!(world.disks[1].has(b"second"));
        }
    }

    /// The server has the first version, but the device was never told. What its user does next is
    /// no conflict with that version, and a deleted file stays deleted.
    #[test]
    fn a_lost_answer_does_not_turn_the_next_change_into_a_conflict() {
        type Change = fn(&mut Disk, &mut Rand64);
        let edit: Change = |disk, rng| disk.write("a".into(), rng);
        let relocate: Change = |disk, _| disk.relocate("a", "b");
        let delete: Change = |disk, _| drop(disk.remove("a"));
        for (next, paths) in [(edit, &["a"][..]), (relocate, &["b"]), (delete, &[])] {
            for is_killed in [false, true] {
                let mut world = World::new(Engine::default(), 2, Rand64::new(0));
                change(&mut world, edit);
                world.devices[0].scan(&world.disks[0]).unwrap();
                world.step(0, Some(Fault::AnswerLost)).unwrap();
                assert_eq!(world.server.paths().len(), 1);
                if is_killed {
                    world.devices[0].restart(&world.disks[0]).unwrap();
                }
                change(&mut world, next);
                assert_eq!(world.settle(), Ok(()));
                assert!(
                    world.disks[1]
                        .iter()
                        .map(|(path, _)| path)
                        .eq(paths.iter().copied())
                );
            }
        }
    }

    /// The device gave up on a request, and the user took the change back before the next one. If
    /// the first one still had an effect, others would see a file that nobody has.
    #[test]
    fn a_request_that_was_overtaken_has_no_effect() {
        let mut world = World::new(Engine::default(), 2, Rand64::new(0));
        change(&mut world, |disk, rng| disk.write("a".into(), rng));
        world.devices[0].scan(&world.disks[0]).unwrap();
        world.step(0, Some(Fault::RequestLate)).unwrap();
        change(&mut world, |disk, _| drop(disk.remove("a")));
        // The late one arrives at the end of the pause.
        assert_eq!(world.settle(), Ok(()));
    }

    #[test]
    fn an_answer_that_was_overtaken_has_no_effect() {
        let mut world = World::new(Engine::default(), 2, Rand64::new(0));
        change(&mut world, |disk, rng| disk.write("a".into(), rng));
        world.catch_up(0).unwrap();
        world.pull(1, Some(Fault::AnswerLate)).unwrap();
        world.pull(1, None).unwrap();
        assert_eq!(world.deliver_late(), Ok(()));
        world.settle().unwrap();
    }

    /// The second device did what the first user did, but was killed before it could record that.
    /// After the restart its own user changes the same thing, having seen what the first one did.
    #[test]
    fn a_download_that_was_not_recorded_is_no_change_by_the_user() {
        type Change = fn(&mut Disk, &mut Rand64);
        let edit: Change = |disk, rng| disk.write("a".into(), rng);
        let relocate: Change = |disk, _| disk.relocate("a", "b");
        let cases: [(Change, Change, &[&str]); 3] = [
            (edit, edit, &["a"]),
            (relocate, |disk, _| disk.relocate("b", "c"), &["c"]),
            (
                |disk, rng| disk.create("new".into(), None, rng),
                |disk, _| drop(disk.remove("new")),
                &["a"],
            ),
        ];
        for (first, second, paths) in cases {
            let mut world = World::new(Engine::default(), 2, Rand64::new(0));
            change(&mut world, edit);
            world.settle().unwrap();
            change(&mut world, first);
            world.catch_up(0).unwrap();
            world.pull(1, None).unwrap();
            let World {
                devices,
                disks,
                server,
                kept,
                rng,
                ..
            } = &mut world;
            let killed = Some(Fault::Killed);
            devices[1]
                .sync_one(&mut disks[1], server, kept, rng, killed)
                .unwrap();
            assert!(disks[1].items() == disks[0].items());
            devices[1].restart(&disks[1]).unwrap();
            let old = disks[1].items();
            second(&mut disks[1], rng);
            world.users.record(&old, &world.disks[1].items());
            world.users.contradicted = true;
            assert_eq!(world.settle(), Ok(()));
            assert!(
                world.disks[0]
                    .iter()
                    .map(|(path, _)| path)
                    .eq(paths.iter().copied())
            );
        }
    }

    fn put(disk: &mut Disk, id: u128, path: &str, bytes: Option<&str>) {
        let (id, bytes) = (FileId(id), bytes.map(Into::into));
        disk.put(path.into(), Entry { id, bytes });
    }

    /// The first user makes room and adds a folder with a file, the second one has no space for
    /// them, nor for the copy if both edited the same file. Everything else must go on, above all
    /// what makes room.
    #[test]
    fn a_full_disk_holds_up_only_what_needs_space() {
        for is_conflict in [false, true] {
            let mut world = World::new(Engine::default(), 2, Rand64::new(0));
            change(&mut world, |disk, _| {
                put(disk, 7, "both", Some("0"));
                put(disk, 8, "big", Some("0"));
                put(disk, 9, "a", Some("1"));
            });
            world.settle().unwrap();
            change(&mut world, |disk, _| {
                put(disk, 1, "new", None);
                put(disk, 2, "new/x", Some("2"));
                disk.remove("big");
                disk.relocate("a", "new/a");
                if is_conflict {
                    put(disk, 7, "both", Some("first"));
                }
            });
            world.catch_up(0).unwrap();
            put(&mut world.disks[1], 3, "mine", Some("3"));
            if is_conflict {
                put(&mut world.disks[1], 7, "both", Some("second"));
            }
            world.devices[1].scan(&world.disks[1]).unwrap();
            world.pull(1, None).unwrap();
            let mut steps = 0;
            while world.step(1, Some(Fault::DiskFull)).unwrap() {
                steps += 1;
                assert!(steps < 10, "no end");
            }
            let paths = |world: &World| -> Vec<String> {
                let entries = world.disks[1].iter();
                entries.map(|(path, _)| path.to_string()).collect()
            };
            assert_eq!(paths(&world), ["a", "both", "mine"]);
            assert_eq!(world.disks[1].has(b"second"), is_conflict);
            assert!(world.server.paths().contains_key("mine"));
            // Now there is space again.
            world.catch_up(1).unwrap();
            let mut expected = vec!["both", "mine", "new", "new/a", "new/x"];
            if is_conflict {
                expected.insert(1, "both (conflict)");
                assert!(world.disks[1].has(b"first") && world.disks[1].has(b"second"));
            }
            assert_eq!(paths(&world), expected);
        }
    }

    /// There is space again right after the copy did not fit. Another file has the same bytes, so
    /// none would be lost without the copy, but its user may change or delete that one any time.
    #[test]
    fn a_file_is_not_replaced_before_its_copy_fits() {
        // Whether the device uploads or downloads first depends on the seed.
        for seed in 0..8 {
            let mut world = World::new(Engine::default(), 2, Rand64::new(seed));
            change(&mut world, |disk, _| {
                put(disk, 1, "a", Some("0"));
                put(disk, 2, "same", Some("second"));
            });
            world.settle().unwrap();
            change(&mut world, |disk, _| put(disk, 1, "a", Some("first")));
            world.catch_up(0).unwrap();
            put(&mut world.disks[1], 1, "a", Some("second"));
            for name in ["x", "y", "z"] {
                let id = FileId(name.as_bytes()[0].into());
                put(&mut world.disks[1], id.0, name, Some(name));
            }
            world.devices[1].scan(&world.disks[1]).unwrap();
            world.pull(1, None).unwrap();
            world.step(1, Some(Fault::DiskFull)).unwrap();
            while world.sync_one(1).unwrap() {}
            // The next plan tries the copy again, even without a scan.
            while world.sync_one(1).unwrap() {}
            let bytes = |path| {
                world.disks[1]
                    .get(path)
                    .and_then(|entry| entry.bytes.clone())
            };
            assert_eq!(bytes("a"), Some(b"first".into()));
            assert_eq!(bytes("a (conflict)"), Some(b"second".into()));
        }
    }

    /// The first sync of a large folder, and that of a second device. An engine or device that
    /// starts over after every operation would need hours.
    #[test]
    fn first_sync_of_many_files_is_fast() {
        const FILES: usize = 100_000;
        let mut world = World::new(Engine::default(), 2, Rand64::new(0));
        change(&mut world, |disk, rng| {
            for file in 0..FILES {
                let folder = (file / 100).to_string();
                let path = format!("{folder}/{file}");
                disk.create(folder, None, rng);
                disk.create(path, Some(file.to_string().into_bytes()), rng);
            }
        });
        for device in 0..2 {
            let start = Instant::now();
            assert!(world.catch_up(device).unwrap() > FILES);
            let elapsed = start.elapsed();
            assert!(elapsed < Duration::from_secs(10), "took {elapsed:?}");
        }
        world.settle().unwrap();
        assert_eq!(world.kept.len(), FILES);
    }
}
