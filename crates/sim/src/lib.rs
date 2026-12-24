//! Simulator: runs engines against an in-memory server and file system with random faults.

mod device;
mod disk;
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
use engine::{FileId, Op, Synced, Tree};
use oorandom::Rand64;
use server::Server;
use users::Users;

/// What the last synced, remote and local trees should become.
pub type Merge = fn(&mut Synced, &Tree, &Tree) -> Option<Tree>;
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
    for _ in 0..events {
        let device = world.rng.rand_range(0..devices as u64) as usize;
        match world.rng.rand_range(0..20) {
            0 => world.settle()?,
            1 => {
                world.catch_up(device)?;
            }
            2 | 3 => world.devices[device].scan(&world.disks[device])?,
            4 => world.devices[device].pull(&world.server)?,
            5..10 => {
                world.sync_one(device)?;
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
            devices: (0..devices).map(|_| Device::new(engine)).collect(),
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

    fn sync_one(&mut self, device: usize) -> Result<bool, String> {
        self.devices[device].sync_one(
            &mut self.disks[device],
            &mut self.server,
            &mut self.kept,
            &mut self.rng,
        )
    }

    /// One device syncs until it has nothing left to do. Returns how many operations it did.
    fn catch_up(&mut self, device: usize) -> Result<usize, String> {
        self.devices[device].scan(&self.disks[device])?;
        self.devices[device].pull(&self.server)?;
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
    /// exactly what the users want, and the server still every byte it ever accepted.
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

    use super::*;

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
        world.devices[0] = Device::new(Engine::default());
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
            world.devices[1].pull(&world.server).unwrap();
            world.disks[1].create(new.into(), Some(b"second".into()), &mut world.rng);
            let before = world.disks[1].get(stays).cloned();
            while world.sync_one(1) == Ok(true) {}
            assert_eq!(world.disks[1].get(stays).cloned(), before);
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
