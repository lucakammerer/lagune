//! Simulator: runs engines against an in-memory server and file system with random faults.

mod device;
mod disk;
mod server;

use std::{
    collections::{BTreeMap, BTreeSet},
    iter,
    sync::mpsc::{self, RecvTimeoutError},
    thread,
    time::Duration,
};

use device::Device;
use disk::Disk;
use engine::{FileId, Op, Tree};
use oorandom::Rand64;
use server::Server;

/// The engine under test: what to send so that the last synced tree becomes the local one.
pub type Plan = fn(&Tree, &Tree) -> Vec<Op>;

/// A history takes milliseconds at most, so this is a hang even on a busy machine.
const HANG: Duration = Duration::from_secs(10);
/// The most that one file can need: an edit, a detour and the move to its place.
const OPERATIONS_PER_FILE: usize = 3;

/// Runs the history of `seed` and describes the first violation. The history has its own thread,
/// so that a panic or an endless loop in the engine is reported with its seed as well.
pub fn check(seed: u64, plan: Plan) -> Result<(), String> {
    let (sender, receiver) = mpsc::channel();
    thread::spawn(move || sender.send(history(seed, plan)));
    match receiver.recv_timeout(HANG) {
        Ok(result) => result,
        Err(RecvTimeoutError::Disconnected) => Err("panicked".into()),
        Err(RecvTimeoutError::Timeout) => Err("hangs".into()),
    }
    .map_err(|violation| format!("seed {seed}: {violation}"))
}

fn history(seed: u64, plan: Plan) -> Result<(), String> {
    let rng = &mut Rand64::new(seed.into());
    let mut disk = Disk::default();
    let mut device = Device::new(plan);
    let mut server = Server::default();
    let mut kept = BTreeSet::new();
    for _ in 0..rng.rand_range(1..100) {
        match rng.rand_range(0..20) {
            0 => settle(&disk, &mut device, &mut server, &mut kept, rng)?,
            1 | 2 => device.scan(&disk, rng)?,
            3..8 => {
                device.sync_one(&disk, &mut server, &mut kept, rng)?;
            }
            _ => disk.change(rng),
        }
    }
    settle(&disk, &mut device, &mut server, &mut kept, rng)
}

/// The user pauses and everything is synced. Then the server must have exactly what is on the
/// disk, and still every byte it ever accepted, which are those in `kept`.
fn settle(
    disk: &Disk,
    device: &mut Device,
    server: &mut Server,
    kept: &mut BTreeSet<Vec<u8>>,
    rng: &mut Rand64,
) -> Result<(), String> {
    device.scan(disk, rng)?;
    let most = OPERATIONS_PER_FILE * (disk.iter().count() + server.paths().len());
    let mut operations = 0;
    while device.sync_one(disk, server, kept, rng)? {
        operations += 1;
        if operations > most {
            return Err(format!("no end after {operations} operations"));
        }
    }
    let on_disk: BTreeMap<_, _> = disk
        .iter()
        .map(|(path, entry)| (path.to_string(), entry.bytes.as_deref()))
        .collect();
    let on_server = server.paths();
    if on_disk != on_server {
        return Err(format!("differ: disk {on_disk:?}, server {on_server:?}"));
    }
    let versions = server.versions();
    match kept.iter().find(|bytes| !versions.contains(bytes)) {
        Some(bytes) => Err(format!("lost {bytes:?}")),
        None => Ok(()),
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

    /// The first version was sent, but there was no pause before the second one replaced it.
    #[test]
    fn catches_the_loss_of_a_version_sent_between_two_pauses() {
        let rng = &mut Rand64::new(0);
        let (mut disk, mut server) = (Disk::default(), Server::default());
        let mut device = Device::new(engine::plan);
        let mut kept = BTreeSet::new();
        for _ in 0..2 {
            disk.write("a".into(), rng);
            device.scan(&disk, rng).unwrap();
            assert_eq!(
                device.sync_one(&disk, &mut server, &mut kept, rng),
                Ok(true)
            );
        }
        settle(&disk, &mut device, &mut server, &mut kept, rng).unwrap();

        // An empty server gets the second version again, but never had the first.
        let (mut device, mut server) = (Device::new(engine::plan), Server::default());
        let result = settle(&disk, &mut device, &mut server, &mut kept, rng);
        assert!(result.is_err_and(|violation| violation.contains("lost")));
    }

    /// The first sync of a large folder, with all checks. An engine or device that starts over
    /// after every operation would need hours.
    #[test]
    fn first_sync_of_many_files_is_fast() {
        const FILES: usize = 100_000;
        let rng = &mut Rand64::new(0);
        let (mut disk, mut server) = (Disk::default(), Server::default());
        for file in 0..FILES {
            let folder = (file / 100).to_string();
            let path = format!("{folder}/{file}");
            disk.create(folder, None);
            disk.create(path, Some(file.to_string().into_bytes()));
        }
        let mut device = Device::new(engine::plan);
        let mut kept = BTreeSet::new();
        let start = Instant::now();
        settle(&disk, &mut device, &mut server, &mut kept, rng).unwrap();
        let elapsed = start.elapsed();
        assert_eq!(kept.len(), FILES);
        assert!(elapsed < Duration::from_secs(10), "took {elapsed:?}");
    }
}
