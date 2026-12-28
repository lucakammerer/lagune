//! Devices do anything between any two steps of a collection, and it between any two steps of theirs.
//! The same seed always leads to the same history.

use std::{
    collections::HashSet,
    env,
    fs::{self, File},
    io::Write,
    mem,
    path::{Path, PathBuf},
    process::{self, Command},
    thread,
};

use blake3::Hash;
use engine::{Content, FileId, Kind, Op};
use oorandom::Rand64;
use protocol::{Batch, Cursor, RESTORED, Refusal};

use super::KEPT;
use crate::{Error, Request, Server, history, lock};
#[path = "../../tests/common/lock.rs"]
mod opening;

const DAY: i64 = 24 * 60 * 60;
const DEVICES: usize = 3;
/// So few that files share them, and that one which was garbage is needed again.
const CHUNKS: [&[u8]; 6] = [b"a", b"b", b"c", b"d", b"e", b"f"];
const NAMES: [&str; 3] = ["x", "y", "z"];

fn open(folder: &Path) -> Server {
    let open = || {
        Server::open(folder).map_err(|error| match error {
            Error::Storage(error) => error,
            other => panic!("{other:?}"),
        })
    };
    opening::wait_for_lock(open).unwrap()
}

/// In memory if possible, because every step waits for the disk. Removed at the end, but not if the
/// test failed.
fn empty_folder(test: &str) -> PathBuf {
    let memory = Path::new("/dev/shm");
    let parent = if memory.is_dir() {
        memory.into()
    } else {
        env::temp_dir()
    };
    let folder = parent.join(format!("cloud-{test}-{}", process::id()));
    let _ = fs::remove_dir_all(&folder);
    fs::create_dir(&folder).unwrap();
    folder
}

fn is_there(server: &Server, chunk: &[u8]) -> bool {
    server.store.get(&blake3::hash(chunk)).is_ok()
}

/// The only file of a test that needs no more.
fn create(chunk: &[u8]) -> Op {
    Op::Create {
        id: FileId(1),
        parent: FileId::ROOT,
        name: "x".into(),
        kind: Kind::File(Content(blake3::hash(chunk).into())),
    }
}

fn edit(chunk: &[u8]) -> Op {
    Op::Edit {
        id: FileId(1),
        content: Content(blake3::hash(chunk).into()),
    }
}

/// What a device or the collection is about to do. Everything that can wait for a lock or the disk is
/// one step.
#[derive(Default)]
enum Next {
    #[default]
    Nothing,
    Put(Vec<Hash>, Batch),
    Hold(Batch),
    Verify(Held, Batch),
    Answer(Held, Result<(), Error>, Batch),
}

type Held = std::sync::Arc<Vec<Hash>>;

#[derive(Default)]
enum Collection {
    #[default]
    Nothing,
    Listed(HashSet<Hash>),
    Condemned(Vec<Hash>),
}

struct World {
    folder: PathBuf,
    /// `None` only while it restarts.
    server: Option<Server>,
    rng: Rand64,
    now: i64,
    /// After how many days a version that was replaced may go.
    days: Option<u32>,
    /// When each entry of the journal was made, by the clock of this simulation.
    times: Vec<i64>,
    number: i64,
    devices: [Next; DEVICES],
    collection: Collection,
    /// How many chunks were removed, and how many files arrived.
    removed: usize,
    accepted: usize,
}

impl World {
    fn new(folder: &Path, seed: u128, days: Option<u32>) -> Self {
        Self {
            folder: folder.into(),
            server: Some(open(folder)),
            rng: Rand64::new(seed),
            now: 0,
            days,
            times: Vec::new(),
            number: 0,
            devices: Default::default(),
            collection: Collection::default(),
            removed: 0,
            accepted: 0,
        }
    }

    fn server(&self) -> &Server {
        self.server.as_ref().unwrap()
    }

    /// A device does this now. `chunk` is all that the file has.
    fn send(&mut self, op: Op, chunk: &[u8]) {
        self.number += 1;
        let request = Request {
            device: 1,
            number: self.number,
            cursor: self.cursor(),
            batch: vec![(op, vec![self.server().store.put(chunk).unwrap()])],
        };
        self.server().handle(&request).unwrap();
        self.date_entries();
    }

    fn pick(&mut self, len: usize) -> usize {
        self.rng.rand_range(0..len as u64) as usize
    }

    fn cursor(&self) -> Cursor {
        let journal = lock(&self.server().journal);
        let (_, cursors) = journal.current.as_ref().unwrap();
        *cursors.last().unwrap()
    }

    /// Anything that a user can do with the file of one of the names.
    fn change(&mut self) -> Batch {
        let name = NAMES[self.pick(NAMES.len())];
        let there = {
            let journal = lock(&self.server().journal);
            let (tree, _) = journal.current.as_ref().unwrap();
            tree.at(FileId::ROOT, name)
        };
        if let Some(id) = there
            && self.pick(3) == 0
        {
            return vec![(Op::Delete { id }, Vec::new())];
        }
        let chunks: Vec<_> = (0..self.pick(4))
            .map(|_| CHUNKS[self.pick(CHUNKS.len())])
            .collect();
        let content = Content(blake3::hash(&chunks.concat()).into());
        let hashes = chunks.iter().map(|chunk| blake3::hash(chunk)).collect();
        let op = match there {
            Some(id) => Op::Edit { id, content },
            None => Op::Create {
                id: FileId(self.rng.rand_u64().into()),
                parent: FileId::ROOT,
                name: name.into(),
                kind: Kind::File(content),
            },
        };
        vec![(op, hashes)]
    }

    fn step_of_device(&mut self, device: usize) {
        self.devices[device] = match mem::take(&mut self.devices[device]) {
            Next::Nothing => Next::Hold(self.change()),
            Next::Put(mut missing, batch) => match missing.pop() {
                // It gives up, and what it has sent is garbage.
                Some(_) if self.pick(8) == 0 => Next::Nothing,
                Some(hash) => {
                    let mut chunks = CHUNKS.iter();
                    let chunk = chunks.find(|chunk| blake3::hash(chunk) == hash);
                    self.server().store.put(chunk.unwrap()).unwrap();
                    Next::Put(missing, batch)
                }
                None => Next::Hold(batch),
            },
            // What `Server::handle` does.
            Next::Hold(batch) => Next::Verify(self.server().hold(&batch), batch),
            Next::Verify(held, batch) => Next::Answer(
                held,
                self.server()
                    .verify(&batch, device as i64 + 1, i64::MAX)
                    .map(|_| ()),
                batch,
            ),
            Next::Answer(_held, Err(Error::Refused(Refusal::Missing(missing))), batch) => {
                Next::Put(missing, batch)
            }
            Next::Answer(_held, verified, batch) => {
                verified.unwrap();
                self.number += 1;
                let request = Request {
                    device: device as i64 + 1,
                    number: self.number,
                    cursor: self.cursor(),
                    batch,
                };
                let answer = lock(&self.server().journal).answer(&request, &[]);
                match answer {
                    Ok(_) => self.accepted += 1,
                    // Another device was faster.
                    Err(Error::Refused(Refusal::Op(_))) => {}
                    Err(error) => panic!("{error:?}"),
                }
                Next::Nothing
            }
        };
    }

    /// What `Server::collect` does.
    fn step_of_collection(&mut self) {
        self.collection = match mem::take(&mut self.collection) {
            Collection::Nothing => Collection::Listed(self.server().store.list().unwrap()),
            Collection::Listed(chunks) => {
                self.now += self.pick(2 * KEPT as usize) as i64;
                Collection::Condemned(self.server().condemn(chunks, self.now, self.days).unwrap())
            }
            Collection::Condemned(mut chunks) => match chunks.pop() {
                Some(chunk) => {
                    self.removed += usize::from(self.server().remove(&chunk).unwrap());
                    Collection::Condemned(chunks)
                }
                None => Collection::Nothing,
            },
        };
    }

    fn restore(&mut self) {
        let path = NAMES[self.pick(NAMES.len())];
        let versions = self.server().versions(path).unwrap();
        if !versions.is_empty() {
            let version = &versions[self.pick(versions.len())];
            let restored = self.server().restore(RESTORED, path, version.number);
            restored.unwrap();
        }
    }

    /// As after `kill -9`.
    fn restart(&mut self) {
        self.devices = Default::default();
        self.collection = Collection::Nothing;
        self.server = None;
        self.server = Some(open(&self.folder));
    }

    fn step(&mut self) {
        match self.pick(64) {
            0 => self.restart(),
            1..4 => self.restore(),
            4..24 => self.step_of_collection(),
            _ => {
                let device = self.pick(DEVICES);
                self.step_of_device(device);
            }
        }
        self.date_entries();
    }

    /// The server took the time of the real clock for them.
    fn date_entries(&mut self) {
        let journal = lock(&self.server().journal);
        let dated = journal.database.execute(
            "UPDATE journal SET time = ?1 WHERE entry > ?2",
            (self.now, self.times.len() as i64),
        );
        drop(journal);
        let len = self.times.len() + dated.unwrap();
        self.times.resize(len, self.now);
    }

    /// All chunks of every version, also of those that were replaced or deleted, unless that was too
    /// long ago. From when they may go, they stay for [`KEPT`]. Takes them from the entries of the
    /// journal, not from the table that the collection reads.
    fn reachable(&self) -> HashSet<Hash> {
        let look = Request {
            device: i64::MAX,
            number: 0,
            cursor: Cursor::START,
            batch: Batch::new(),
        };
        let entries = lock(&self.server().journal).answer(&look, &[]).unwrap();
        let is_needed = |entry: usize, id| {
            // Nothing is ever moved here.
            let mut later = entries.iter().zip(&self.times).skip(entry + 1);
            let replaced = later.find(|((_, op), _)| op.id() == id);
            let age = replaced.map(|(_, time)| self.now - time);
            let kept = self.days.map(|days| i64::from(days) * DAY + KEPT);
            age.is_none_or(|age| kept.is_none_or(|kept| age < kept))
        };
        let versions = entries.iter().enumerate();
        let contents = versions
            .filter(|(entry, (_, op))| is_needed(*entry, op.id()))
            .filter_map(|(_, (_, op))| op.content());
        let chunks = contents.map(|content| self.server().chunks(content).unwrap().unwrap());
        chunks.flatten().collect()
    }
}

/// While `change` reads the chunk `bytes`, everything goes that nobody needs. `now` is in seconds since 1970.
fn collect_during(
    server: &Server,
    folder: &Path,
    now: i64,
    change: impl FnOnce() -> Result<(), Error> + Send,
) {
    // The server waits for its bytes until somebody writes them.
    let name = blake3::hash(b"bytes").to_string();
    let slow = folder.join(&name[..2]).join(&name);
    let _ = fs::remove_file(&slow);
    let made = Command::new("mkfifo").arg(&slow).status().unwrap();
    assert!(made.success());
    thread::scope(|scope| {
        let answer = scope.spawn(change);
        // Waits until the server reads it.
        let mut slow = File::options().write(true).open(&slow).unwrap();
        server.collect(now, Some(1)).unwrap();
        slow.write_all(b"bytes").unwrap();
        drop(slow);
        answer.join().unwrap().unwrap();
    });
    fs::remove_file(&slow).unwrap();
    server.store.put(b"bytes").unwrap();
}

/// What a browser sends and what somebody restores is not in the journal yet, or not any more. The first
/// chunk is old garbage each time, and the server has just seen that it is there.
#[test]
fn what_a_change_under_way_needs_is_not_removed() {
    let folder = empty_folder("under-way");
    let server = open(&folder);
    let chunks = vec![server.store.put(b"some ").unwrap(), blake3::hash(b"bytes")];
    let now = history::seconds();
    server.collect(now, Some(1)).unwrap();
    let upload = || server.create(1, create(b"some bytes"), chunks);
    collect_during(&server, &folder, now + 2 * KEPT, upload);
    assert!(is_there(&server, b"some "), "lost during an upload");

    let (_, seen) = server.look().unwrap();
    server.delete(1, FileId(1), seen).unwrap();
    server.collect(now + 2 * DAY, Some(1)).unwrap();
    let restore = || server.restore(1, "x", 1);
    collect_during(&server, &folder, now + 2 * KEPT, restore);
    assert!(is_there(&server, b"some "), "lost during a restoration");
    fs::remove_dir_all(folder).unwrap();
}

#[test]
fn collection_never_removes_a_reachable_chunk() {
    let folder = empty_folder("simulation");
    for days in [None, Some(20)] {
        simulate(&folder, days);
    }
    fs::remove_dir(folder).unwrap();
}

fn simulate(folder: &Path, days: Option<u32>) {
    let (mut removed, mut accepted) = (0, 0);
    for seed in 0..60 {
        let account = folder.join(seed.to_string());
        fs::create_dir(&account).unwrap();
        let mut world = World::new(&account, seed, days);
        for step in 0..300 {
            world.step();
            for chunk in world.reachable() {
                let read = world.server().store.get(&chunk);
                assert!(read.is_ok(), "seed {seed}, step {step}: {read:?}");
            }
        }

        // When nobody does anything any more, exactly the garbage goes.
        world.restart();
        world.now += i64::from(days.unwrap_or_default()) * DAY;
        world.server().collect(world.now, days).unwrap();
        world.now += KEPT;
        world.server().collect(world.now, days).unwrap();
        let left = world.server().store.list().unwrap();
        assert_eq!(left, world.reachable(), "seed {seed}");
        removed += world.removed;
        accepted += world.accepted;
        fs::remove_dir_all(account).unwrap();
    }
    // Otherwise the histories show nothing.
    assert!(removed > 100, "{removed} chunks were removed");
    assert!(accepted > 1000, "{accepted} changes were accepted");
}

/// If the clock was at its beginning for a while, as after a power failure, what was replaced then
/// looks older than anything. But no entry is older than the one before it.
#[test]
fn a_version_that_was_replaced_while_the_clock_was_wrong_is_not_old() {
    let folder = empty_folder("wrong-clock");
    let mut world = World::new(&folder, 0, Some(20));
    let id = FileId(1);
    let content = |chunk: &[u8]| Content(blake3::hash(chunk).into());
    let ops = [
        Op::Create {
            id,
            parent: FileId::ROOT,
            name: "x".into(),
            kind: Kind::File(content(b"a")),
        },
        Op::Edit {
            id,
            content: content(b"b"),
        },
    ];
    let start = 100 * KEPT;
    for (op, (chunk, time)) in ops.into_iter().zip([(b"a", start), (b"b", 0)]) {
        world.now = time;
        world.number += 1;
        let request = Request {
            device: 1,
            number: world.number,
            cursor: world.cursor(),
            batch: vec![(op, vec![world.server().store.put(chunk).unwrap()])],
        };
        world.server().handle(&request).unwrap();
        world.date_entries();
    }
    let server = world.server();
    for days in [0, 19, 20, 49, 50] {
        server.collect(start + days * DAY, Some(20)).unwrap();
        assert_eq!(is_there(server, b"a"), days < 50, "after {days} days");
        assert!(is_there(server, b"b"));
    }
    drop(world);
    fs::remove_dir_all(folder).unwrap();
}

/// The version is still in the journal, and its bytes are there. Only the table that says which ones is
/// damaged.
#[test]
fn a_version_that_lost_its_list_keeps_its_chunks() {
    let folder = empty_folder("lost-list");
    let server = open(&folder);
    server.store.put(b"a").unwrap();
    let op = Op::Create {
        id: FileId(1),
        parent: FileId::ROOT,
        name: "x".into(),
        kind: Kind::File(Content(blake3::hash(b"a").into())),
    };
    let request = Request {
        device: 1,
        number: 1,
        cursor: Cursor::START,
        batch: vec![(op, vec![blake3::hash(b"a")])],
    };
    server.handle(&request).unwrap();
    let forget = "DELETE FROM contents";
    let forgotten = lock(&server.journal).database.execute(forget, ());
    assert_eq!(forgotten.unwrap(), 1);
    for now in [0, KEPT] {
        server.collect(now, None).unwrap_err();
        assert!(is_there(&server, b"a"), "at {now}");
    }
    fs::remove_dir_all(folder).unwrap();
}

/// A version that is gone has no list either, but nothing is damaged then, also if the server is started
/// without a number of days later. If somebody makes it again, it is like any other.
#[test]
fn collection_goes_on_after_a_version_is_gone() {
    let folder = empty_folder("goes-on");
    let mut world = World::new(&folder, 0, Some(20));
    world.send(create(b"a"), b"a");
    world.send(edit(b"b"), b"b");
    let server = world.server();
    for (day, days) in [(20, Some(20)), (50, Some(20)), (51, Some(20)), (52, None)] {
        server.collect(day * DAY, days).unwrap();
        assert_eq!(is_there(server, b"a"), day < 50, "after {day} days");
    }
    server.store.put(b"c").unwrap();
    for (day, is_left) in [(53, true), (83, false)] {
        server.collect(day * DAY, None).unwrap();
        assert_eq!(is_there(server, b"c"), is_left, "after {day} days");
        assert!(is_there(server, b"b"));
    }

    world.send(edit(b"a"), b"a");
    let server = world.server();
    let forget = "DELETE FROM contents WHERE content = ?1";
    let forgotten = lock(&server.journal)
        .database
        .execute(forget, [blake3::hash(b"a").as_bytes()]);
    assert_eq!(forgotten.unwrap(), 1);
    for day in [84, 114] {
        server.collect(day * DAY, None).unwrap_err();
        assert!(is_there(server, b"a"), "after {day} days");
    }
    drop(world);
    fs::remove_dir_all(folder).unwrap();
}

/// The version was garbage once, came back, and was replaced again before a collection could see that. When
/// it was noticed first does not count any more.
#[test]
fn a_version_that_came_back_stays_as_long_as_any_other() {
    let folder = empty_folder("came-back");
    let mut world = World::new(&folder, 0, Some(20));
    world.send(create(b"a"), b"a");
    world.send(edit(b"b"), b"b");
    world.server().collect(20 * DAY, Some(20)).unwrap();
    world.now = 21 * DAY;
    world.send(edit(b"a"), b"a");
    world.send(edit(b"c"), b"c");
    // The server was off until then.
    for (day, is_left) in [(42, true), (50, true), (71, true), (72, false)] {
        world.server().collect(day * DAY, Some(20)).unwrap();
        assert_eq!(is_there(world.server(), b"a"), is_left, "after {day} days");
    }
    drop(world);
    fs::remove_dir_all(folder).unwrap();
}

/// It does not know the table `gone`, so it leaves a version in there that somebody makes again.
#[test]
fn collection_goes_on_after_an_older_server_ran_in_between() {
    let folder = empty_folder("older-server");
    let mut world = World::new(&folder, 0, Some(20));
    world.send(create(b"a"), b"a");
    world.send(edit(b"b"), b"b");
    for day in [20, 50] {
        world.server().collect(day * DAY, Some(20)).unwrap();
    }
    assert!(!is_there(world.server(), b"a"));
    world.now = 51 * DAY;
    world.send(edit(b"a"), b"a");
    let left = lock(&world.server().journal).database.execute(
        "INSERT INTO gone VALUES (?1)",
        [blake3::hash(b"a").as_bytes()],
    );
    assert_eq!(left.unwrap(), 1);
    world.now = 52 * DAY;
    world.send(edit(b"b"), b"b");
    for (day, is_left) in [(80, true), (110, false), (111, false)] {
        world.server().collect(day * DAY, Some(20)).unwrap();
        assert_eq!(is_there(world.server(), b"a"), is_left, "after {day} days");
        assert!(is_there(world.server(), b"b"));
    }
    drop(world);
    fs::remove_dir_all(folder).unwrap();
}

/// The server looks for that when it starts, but it can run for years. If the last change of a file is
/// missing, the version that the file has now looks like one that was replaced long ago.
#[test]
fn a_journal_in_which_an_entry_is_missing_takes_no_version_with_it() {
    let folder = empty_folder("lost-entry");
    let mut world = World::new(&folder, 0, Some(20));
    world.send(create(b"a"), b"a");
    world.send(edit(b"b"), b"b");
    world.send(edit(b"a"), b"a");
    let other = Op::Create {
        id: FileId(2),
        parent: FileId::ROOT,
        name: "y".into(),
        kind: Kind::File(Content(blake3::hash(b"c").into())),
    };
    world.send(other, b"c");
    let server = world.server();
    let forget = "DELETE FROM journal WHERE entry = 3";
    let forgotten = lock(&server.journal).database.execute(forget, ());
    assert_eq!(forgotten.unwrap(), 1);
    for day in [20, 50] {
        server.collect(day * DAY, Some(20)).unwrap_err();
        assert!(is_there(server, b"a"), "after {day} days");
    }
    drop(world);
    fs::remove_dir_all(folder).unwrap();
}

/// In bytes.
#[cfg(target_os = "linux")]
fn memory() -> usize {
    let status = fs::read_to_string("/proc/self/status").unwrap();
    let line = status.lines().find_map(|line| line.strip_prefix("VmRSS:"));
    let kib = line.unwrap().trim().strip_suffix(" kB").unwrap();
    kib.parse::<usize>().unwrap() * 1024
}

/// Until the next request of the account, which may never come.
#[test]
#[cfg(target_os = "linux")]
fn nothing_of_a_request_that_is_done_stays_in_memory() {
    let folder = empty_folder("held-memory");
    let server = open(&folder);
    let op = Op::Delete { id: FileId(1) };
    let batch = vec![(op, vec![blake3::hash(b"a"); 2 << 20])];
    let before = memory();
    drop(server.hold(&batch));
    let growth = memory().saturating_sub(before);
    assert!(growth < 32 << 20, "{growth} bytes");
    fs::remove_dir_all(folder).unwrap();
}

/// Sending a large file over a slow line takes days. The bytes may also be much older than that, if
/// they were part of an upload before.
#[test]
fn garbage_stays_for_thirty_days_after_it_was_noticed() {
    let folder = empty_folder("thirty-days");
    let server = open(&folder);
    server.store.put(b"a").unwrap();
    for (now, is_left) in [(5, true), (KEPT + 4, true), (KEPT + 5, false)] {
        server.collect(now, None).unwrap();
        assert_eq!(is_there(&server, b"a"), is_left, "at {now}");
    }
    // It has as much time as the first time.
    server.store.put(b"a").unwrap();
    for (now, is_left) in [
        (KEPT + 6, true),
        (2 * KEPT + 5, true),
        (2 * KEPT + 6, false),
    ] {
        server.collect(now, None).unwrap();
        assert_eq!(is_there(&server, b"a"), is_left, "at {now}");
    }
    fs::remove_dir_all(folder).unwrap();
}

/// Whoever restores a server may start it before the journal is back, or with one that is too old. All
/// chunks look like garbage then, however long they have been there.
#[test]
fn a_lost_journal_does_not_take_the_chunks_with_it() {
    let folder = empty_folder("lost-journal");
    let journal = folder.join("journal.sqlite");
    let backup = folder.join("backup.sqlite");
    let server = open(&folder);
    server.store.put(b"a").unwrap();
    let op = Op::Create {
        id: FileId(1),
        parent: FileId::ROOT,
        name: "x".into(),
        kind: Kind::File(Content(blake3::hash(b"a").into())),
    };
    let request = Request {
        device: 1,
        number: 1,
        cursor: Cursor::START,
        batch: vec![(op, vec![blake3::hash(b"a")])],
    };
    server.handle(&request).unwrap();
    server.collect(0, None).unwrap();
    drop(server);

    fs::rename(&journal, &backup).unwrap();
    let server = open(&folder);
    for now in [10 * KEPT, 11 * KEPT - 1] {
        server.collect(now, None).unwrap();
        assert!(is_there(&server, b"a"), "at {now}");
    }
    drop(server);

    fs::rename(&backup, &journal).unwrap();
    let server = open(&folder);
    for now in [11 * KEPT, 13 * KEPT] {
        server.collect(now, None).unwrap();
        assert!(is_there(&server, b"a"), "at {now}");
    }
    fs::remove_dir_all(folder).unwrap();
}

/// The same with a journal that is too old. What it noted as garbage may have been needed since, and
/// the devices know that even if this journal does not.
#[test]
fn an_old_journal_does_not_take_the_chunks_with_it() {
    let folder = empty_folder("old-journal");
    let journal = folder.join("journal.sqlite");
    let [backup, right] = ["backup", "right"].map(|name| folder.join(name));
    let server = open(&folder);
    // An upload that takes long, or one that was given up and is tried again later.
    server.store.put(b"a").unwrap();
    server.collect(0, None).unwrap();
    drop(server);
    fs::copy(&journal, &backup).unwrap();

    let server = open(&folder);
    let op = Op::Create {
        id: FileId(1),
        parent: FileId::ROOT,
        name: "x".into(),
        kind: Kind::File(Content(blake3::hash(b"a").into())),
    };
    let mut request = Request {
        device: 1,
        number: 1,
        cursor: Cursor::START,
        batch: vec![(op, vec![blake3::hash(b"a")])],
    };
    let entries = server.handle(&request).unwrap();
    drop(server);

    fs::rename(&journal, &right).unwrap();
    fs::rename(&backup, &journal).unwrap();
    let server = open(&folder);
    request.number = 2;
    request.cursor = request.cursor.after(&entries[0]);
    request.batch.clear();
    let answer = server.handle(&request);
    assert!(matches!(answer, Err(Error::Refused(Refusal::Ahead))));
    for now in [10 * KEPT, 11 * KEPT - 1] {
        server.collect(now, None).unwrap();
        assert!(is_there(&server, b"a"), "at {now}");
    }
    drop(server);

    fs::rename(&right, &journal).unwrap();
    let server = open(&folder);
    server.collect(13 * KEPT, None).unwrap();
    assert!(is_there(&server, b"a"));
    fs::remove_dir_all(folder).unwrap();
}
