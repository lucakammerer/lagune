//! Simulator: runs engines against an in-memory server and file system with random faults.

mod device;
mod disk;
#[cfg(test)]
mod ignored;
mod real;
#[cfg(test)]
mod restored;
#[cfg(test)]
mod review;
mod server;
pub mod trace;
mod users;

use std::{
    collections::{BTreeMap, BTreeSet},
    fs, iter,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU32, AtomicU64, Ordering::Relaxed},
        mpsc::{self, RecvTimeoutError},
    },
    thread,
    time::Duration,
};

use device::Device;
use disk::{CHOSEN_DETOUR, Disk, Item, Items, NAMES, NAMES_WITH_ALL_RULES, NAMES_WITH_RULES};
use engine::{Aside, FileId, Held, Op, Rules, Said, Scan, Synced, Tree};
use oorandom::Rand64;
use real::Real;
use server::{Data, Fault, Server};
use users::{Known, Users};

/// Only for a review: a bit for every exception that does not count.
pub static WITHOUT: AtomicU32 = AtomicU32::new(0);
/// How often there was a pause, and how often everything was checked after it, only what nobody disputes,
/// and only that nothing is lost. Then all files that a user wants when only the rest is checked, and how many
/// of them are disputed.
pub static CHECKS: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];

/// A bit for every correction that does not count.
pub static OLD: AtomicU32 = AtomicU32::new(0);

pub fn old(correction: u32) -> bool {
    OLD.load(Relaxed) >> correction & 1 == 1
}

fn allows(exception: u32) -> bool {
    WITHOUT.load(Relaxed) >> exception & 1 == 0
}

fn count(check: usize, more: usize) {
    CHECKS[check].fetch_add(more as u64, Relaxed);
}

type Ids = BTreeSet<FileId>;
/// What the last synced, remote and local trees should become without what is ignored, or what has to
/// get out of the way first, if that is possible.
pub type Merge = fn(&mut Synced, &Tree, &Tree, &Ids, &Held) -> Result<Tree, Vec<Aside>>;
/// Whether the scan leaves out something with this id, parent and name, which may be a folder. The
/// tree is the remote one.
pub type IsIgnored = fn(&Scan, &Tree, &Rules, FileId, FileId, &str, bool) -> bool;
/// Notes what stays ignored although others change the rules. The trees are the remote and the local one.
pub type KeepIgnored = fn(&mut Synced, &Tree, &Tree, &BTreeMap<FileId, Option<Said>>, &Held);
/// The second tree together with what is ignored in the third one.
pub type WithIgnored = fn(&Synced, &Tree, &Tree, &Ids) -> Tree;
/// Whether an operation must not be sent yet. The trees are the remote and the local one.
pub type WaitsForRules = fn(&Synced, &Op, &Tree, &Tree, &Held) -> bool;
/// Whether something on the disk only has the same id as what another device has just created. The trees
/// are the remote and the local one.
pub type IsAnother = fn(&Synced, FileId, &Tree, &Tree, &Ids) -> bool;
/// Goes back to what the restored server still has. The trees are what it had before, the local one and
/// what is in both histories, with the operations that led to that.
pub type Rewind = fn(&mut Synced, &Tree, &Tree, &Ids, &Tree, &[Op]);
/// How the first tree becomes the second one.
pub type Plan = fn(&Tree, &Tree) -> Vec<Op>;

/// The engine under test.
#[derive(Clone, Copy)]
pub struct Engine {
    pub is_ignored: IsIgnored,
    pub merge: Merge,
    pub keep_ignored: KeepIgnored,
    pub with_ignored: WithIgnored,
    pub waits_for_rules: WaitsForRules,
    pub is_another: IsAnother,
    pub rewind: Rewind,
    pub plan: Plan,
    /// Whether the device gives a new id to what is deleted while its user has it out of the sync.
    pub gives_new_ids: bool,
}

impl Default for Engine {
    fn default() -> Self {
        Self {
            is_ignored: |scan, _, rules, id, parent, name, is_folder| {
                scan.is_ignored(rules, id, parent, name, is_folder)
            },
            merge: engine::merge,
            keep_ignored: Synced::keep_ignored,
            with_ignored: engine::with_ignored,
            waits_for_rules: Synced::waits_for_rules,
            is_another: Synced::is_another,
            rewind: |synced, remote, local, ignored, common, journal| {
                synced.rewind(remote, local, ignored, common, journal);
            },
            plan: engine::plan,
            gives_new_ids: true,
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
    check_with(seed, engine, None)
}

/// The same with a real folder in `folder` for every device beside its simulated disk. Both must
/// always have the same. They stay there after a violation.
pub fn check_on_disk(seed: u64, folder: &Path) -> Result<(), String> {
    let folder = folder.join(format!("history-{seed}"));
    check_with(seed, Engine::default(), Some(folder))
}

fn check_with(seed: u64, engine: Engine, folder: Option<PathBuf>) -> Result<(), String> {
    let (sender, receiver) = mpsc::channel();
    thread::spawn(move || sender.send(history(seed, engine, folder)));
    match receiver.recv_timeout(HANG) {
        Ok(result) => result,
        Err(RecvTimeoutError::Disconnected) => Err("panicked".into()),
        Err(RecvTimeoutError::Timeout) => Err("hangs".into()),
    }
    .map_err(|violation| format!("seed {seed}: {violation}"))
}

fn history(seed: u64, engine: Engine, folder: Option<PathBuf>) -> Result<(), String> {
    // Smaller seeds are in tests and in DECISIONS.md, so they keep their histories.
    let run = if seed >= 1 << 32 && seed / 2 % 4 == 2 {
        wide_history
    } else {
        usual_history
    };
    run(seed, engine, folder.as_deref())?;
    let removed = folder.map_or(Ok(()), fs::remove_dir_all);
    removed.map_err(|error| format!("cannot clear up: {error}"))
}

fn usual_history(seed: u64, engine: Engine, folder: Option<&Path>) -> Result<(), String> {
    let mut rng = Rand64::new(seed.into());
    let devices = rng.rand_range(1..4) as usize;
    let events = rng.rand_range(1..100 * devices as u64);
    let mut world = World::new(engine, devices, rng);
    world.use_folders(folder)?;
    world.users.may_contradict = world.rng.rand_range(0..2) == 0;
    // Odd seeds have faults. They have a generator of their own, so that the history of an even seed
    // does not depend on them.
    let may_fail = seed % 2 == 1;
    // In an eighth of these, new names fail too. All others are as they were before that was added.
    let names_fail = matches!(seed % 32, 17 | 19);
    // The same goes for rules, in half of either kind.
    world.users.have_rules = seed / 2 % 2 == 1;
    // A quarter of these know `.laguneignore` too. Smaller seeds and the large ones in the tests keep the
    // names they had.
    world.users.have_all_rules = seed >= 1 << 32 && seed / 2 % 8 == 7;
    let mut faults = Rand64::new(!u128::from(seed));
    // And for a server that is restored from a backup, in one of eleven of every kind.
    let may_restore = seed / 4 % 11 == 10;
    let mut restores = Rand64::new(u128::from(seed) << 64);
    // And for computers that go back to a snapshot, in one of 13 without rules. A real folder cannot.
    // Not both: a device that goes back to before a restore that it had noticed can lose changes.
    let may_go_back =
        seed / 4 % 13 == 12 && !may_restore && !world.users.have_rules && folder.is_none();
    let mut snapshots = Rand64::new(u128::from(seed) << 32);
    // And for users who do what the device has just planned, in a quarter with rules.
    let is_hasty = seed >= 1 << 32 && seed / 2 % 8 == 3;
    let mut plans = Rand64::new(!(u128::from(seed) << 64));
    for step in 0..events as usize {
        let generators = &mut [
            &mut world.rng,
            &mut faults,
            &mut restores,
            &mut snapshots,
            &mut plans,
        ];
        if trace::skips(step, generators) {
            continue;
        }
        trace::log(|| format!("--- step {step}"));
        if may_restore {
            match restores.rand_range(0..20) {
                0 | 1 => world.backup = world.server.back_up(),
                2 => world.restore(),
                _ => {}
            }
        }
        let device = world.rng.rand_range(0..devices as u64) as usize;
        if may_go_back {
            match snapshots.rand_range(0..20) {
                0 | 1 => world.take_snapshot(device),
                2 => world.go_back(device)?,
                _ => {}
            }
        }
        if is_hasty && plans.rand_range(0..8) == 0 {
            world.forestall(device, &mut plans)?;
        }
        let mut fault = None;
        if may_fail {
            let fails = faults.rand_range(0..12) as usize;
            fault = FAULTS.get(fails).copied();
            if names_fail && (FAULTS.len()..9).contains(&fails) {
                fault = Some(Fault::NamesFail);
            }
            if faults.rand_range(0..10) == 0 {
                world.deliver_late()?;
            }
        }
        match world.rng.rand_range(0..20) {
            // For as long as the folder is read-only, for example.
            0 | 1 if fault == Some(Fault::NamesFail) => {
                for device in 0..devices {
                    world.sync_all(device, fault)?;
                }
            }
            0 => world.settle()?,
            1 => {
                world.catch_up(device)?;
            }
            2 | 3 => world.devices[device].scan(&world.disks[device])?,
            4 => world.pull(device, fault)?,
            5..10 => {
                world.step(device, fault)?;
            }
            _ => world.change(device)?,
        }
        world.show();
    }
    trace::skips(events as usize, &mut [&mut world.rng]);
    trace::log(|| "--- the end".into());
    world.settle()
}

/// What [`usual_history`] has never or hardly ever: up to six devices, some of them offline for long,
/// pauses that are far apart, names like those of conflict copies, deep folders, a disk that stays
/// full, and kills before anything of a plan is done or while the device starts again.
fn wide_history(seed: u64, engine: Engine, folder: Option<&Path>) -> Result<(), String> {
    let mut rng = Rand64::new(seed.into());
    let devices = rng.rand_range(2..7) as usize;
    let events = rng.rand_range(1..50 * devices as u64);
    // One in so many steps is a pause.
    let pause = [30, 100, 1000][rng.rand_range(0..3) as usize];
    let mut world = World::new(engine, devices, rng);
    world.use_folders(folder)?;
    world.is_wide = true;
    world.users.names.insert(CHOSEN_DETOUR.into());
    world.users.may_contradict = world.rng.rand_range(0..4) != 0;
    let may_fail = seed % 2 == 1;
    let mut is_offline = vec![false; devices];
    for step in 0..events as usize {
        if trace::skips(step, &mut [&mut world.rng]) {
            continue;
        }
        trace::log(|| format!("--- step {step}"));
        if world.rng.rand_range(0..pause) == 0 {
            world.settle()?;
        }
        let device = world.rng.rand_range(0..devices as u64) as usize;
        if world.rng.rand_range(0..30) == 0 {
            is_offline[device] ^= true;
        }
        let mut fault = None;
        if may_fail {
            fault = FAULTS.get(world.rng.rand_range(0..12) as usize).copied();
            if world.rng.rand_range(0..10) == 0 {
                world.deliver_late()?;
            }
            if world.rng.rand_range(0..20) == 0 {
                world.devices[device].is_full ^= true;
            }
            if world.rng.rand_range(0..20) == 0 {
                world.devices[device].prepare(&mut world.disks[device])?;
                world.change_ids(device)?;
                world.kill(device)?;
            }
        }
        match world.rng.rand_range(0..20) {
            0 | 1 if !is_offline[device] => {
                world.catch_up(device)?;
            }
            2 | 3 => world.devices[device].scan(&world.disks[device])?,
            4 | 5 if !is_offline[device] => world.pull(device, fault)?,
            6..13 => {
                // Without a connection it still does what it knows, and every request is lost.
                let fault = match is_offline[device] {
                    true => Some(Fault::RequestLost),
                    false => fault,
                };
                world.step(device, fault)?;
            }
            _ => world.change(device)?,
        }
        world.show();
    }
    trace::skips(events as usize, &mut [&mut world.rng]);
    trace::log(|| "--- the end".into());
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
    /// How much of the journal [`World::note_sent`] has seen.
    noted: usize,
    /// See [`wide_history`].
    is_wide: bool,
    /// What every computer goes back to.
    snapshots: Vec<(Device, Disk, Known)>,
    /// One did since the last pause.
    has_gone_back: bool,
    backup: Data,
    /// The server was restored from it since the last pause. So what a user did before may be gone,
    /// whether somebody disputes it or not.
    is_restored: bool,
    /// What the devices still had when they noticed that. No user has replaced or deleted it since.
    had: BTreeSet<Vec<u8>>,
    /// What of that a user had replaced or deleted before, and on which device, as long as that one has not
    /// sent it.
    unsent: BTreeSet<(usize, FileId, Vec<u8>)>,
    /// What users replaced or deleted since the last pause, and on which device. A restored server can forget
    /// that before the others hear of it, and then they send it again.
    replaced: BTreeSet<(usize, FileId, Vec<u8>)>,
}

/// Whether the entry at `index` replaced or deleted the file `id` when it had just these bytes.
fn replaces(journal: &[(i64, Op)], index: usize, id: FileId, bytes: &[u8]) -> bool {
    let (_, op) = &journal[index];
    let mut before = journal[..index].iter().rev();
    let content = before.find_map(|(_, op)| op.content().filter(|_| op.id() == id));
    op.id() == id
        && matches!(op, Op::Edit { .. } | Op::Delete { .. })
        && content == Some(server::hash(bytes))
        && op.content() != content
}

/// The id that the engine gives the first conflict copy of `id` with these bytes.
fn first_copy(id: FileId, bytes: &[u8]) -> FileId {
    let halves = server::hash(bytes).0.as_chunks::<16>().0.first().copied();
    FileId(id.0.wrapping_add(halves.map_or(0, u128::from_le_bytes)))
}

impl World {
    fn new(engine: Engine, devices: usize, rng: Rand64) -> Self {
        let users = Users::new(devices);
        let empty = |id| (Device::new(id, engine), Disk::default(), users.known_by(id));
        let snapshots = (0..devices).map(empty).collect();
        Self {
            rng,
            server: Server::default(),
            devices: (0..devices).map(|id| Device::new(id, engine)).collect(),
            disks: vec![Disk::default(); devices],
            users,
            kept: BTreeSet::new(),
            noted: 0,
            is_wide: false,
            snapshots,
            has_gone_back: false,
            backup: Data::default(),
            is_restored: false,
            had: BTreeSet::new(),
            unsent: BTreeSet::new(),
            replaced: BTreeSet::new(),
        }
    }

    fn show(&self) {
        for (id, disk) in self.disks.iter().enumerate() {
            trace::state(format!("disk {id}"), || disk.show());
            trace::state(format!("synced {id}"), || self.devices[id].show());
        }
        trace::state("server".into(), || self.server.show());
        trace::state("latest".into(), || {
            let latest = self.users.latest.iter();
            let latest: Vec<_> = latest.map(|it| String::from_utf8_lossy(it)).collect();
            format!("{latest:?}")
        });
        trace::state("disputed".into(), || format!("{:?}", self.users.disputed));
        trace::state("wanted".into(), || {
            let wanted = self.users.wanted.iter();
            let wanted = wanted.map(|(id, item)| {
                let bytes = item.bytes.as_deref().map(String::from_utf8_lossy);
                format!("{id:?} {:?} {bytes:?}", item.place)
            });
            wanted.collect::<Vec<_>>().join(", ")
        });
    }

    /// Every device also has a real folder in `folder`.
    fn use_folders(&mut self, folder: Option<&Path>) -> Result<(), String> {
        let Some(folder) = folder else {
            return Ok(());
        };
        for (id, device) in self.devices.iter_mut().enumerate() {
            let real = Real::new(&folder.join(id.to_string()));
            device.real = Some(real.map_err(|error| format!("no folder: {error}"))?);
        }
        Ok(())
    }

    /// Without rules, everything is sent because its user just created it.
    fn note_sent(&mut self) {
        let journal = self.server.since(0);
        for (index, (device, op)) in journal.iter().enumerate().skip(self.noted) {
            let device = *device as usize;
            // From now on it is so for all, also if the server forgets it again.
            self.unsent.retain(|(other, id, bytes)| {
                let is_sent = *other == device && replaces(journal, index, *id, bytes);
                if is_sent {
                    self.had.remove(bytes);
                }
                !is_sent
            });
            if let Op::Create {
                id, parent, name, ..
            } = op
                && self.users.have_rules
            {
                let place = (*parent, name.clone());
                let item = Item { place, bytes: None };
                self.users.sent_new(device, *id, &item);
            }
        }
        self.noted = journal.len();
    }

    fn take_snapshot(&mut self, device: usize) {
        trace::log(|| format!("snapshot of {device}"));
        let (this, disk) = (&self.devices[device], &self.disks[device]);
        let known = self.users.known_by(device);
        self.snapshots[device] = (this.stored(this.id), disk.clone(), known);
    }

    /// The whole computer is as it was at its last snapshot, for example a virtual machine, or before
    /// its first sync if there is none. Then its user logs in again. So what the device sent since the
    /// snapshot counts as sent by another one.
    fn go_back(&mut self, device: usize) -> Result<(), String> {
        trace::log(|| format!("{device} goes back"));
        let old = self.devices[device].id;
        self.server.retire(old);
        let (stored, disk, known) = &self.snapshots[device];
        let items = disk.items();
        let unsent = items.iter();
        let unsent = unsent.filter(|(id, item)| !stored.is_sent(**id, item));
        let unsent = unsent.map(|(id, _)| *id);
        // What nobody else ever had is gone with this disk. That can be something that got a new id when the
        // computer had gone back before. No user did that, so the log does not know it.
        let only_here = self.disks[device].items().into_keys();
        let only_here = only_here.filter(|&id| !self.server.had(id));
        let unsent = unsent.chain(only_here).collect();
        self.users.go_back(device, known.clone(), unsent, &items);
        self.has_gone_back = true;
        self.replaced.retain(|(other, ..)| *other != device);
        self.devices[device] = stored.stored(old + self.devices.len());
        self.devices[device].went_back = true;
        self.disks[device] = disk.clone();
        // What was only on this disk is gone.
        let (kept, disks) = (&self.kept, &self.disks);
        let is_left = |bytes: &Vec<u8>| disks.iter().any(|disk| disk.has(bytes));
        let latest = &mut self.users.latest;
        latest.retain(|bytes| kept.contains(bytes) || is_left(bytes));
        self.devices[device].restart(&mut self.disks[device])?;
        self.change_ids(device)
    }

    /// The server loses everything since the last backup. What the users did before that and after it
    /// can contradict each other.
    fn restore(&mut self) {
        trace::log(|| "the server is restored".into());
        self.note_sent();
        self.server.restore(self.backup.clone());
        self.noted = self.server.since(0).len();
        // If a user has replaced or deleted the rest, the server was the only one that still had it.
        let disks = &self.disks;
        let is_left = |bytes: &Vec<u8>| disks.iter().any(|disk| disk.has(bytes));
        self.had.retain(is_left);
        self.is_restored = true;
        self.users.contradicted = true;
    }

    /// The user gives files the names that the device has planned for them, before it does that. Often they
    /// also make a rule for these names, before or after that, and the device may be killed.
    fn forestall(&mut self, device: usize, rng: &mut Rand64) -> Result<(), String> {
        trace::log(|| format!("the user of {device} may be hasty"));
        self.devices[device].prepare(&mut self.disks[device])?;
        self.change_ids(device)?;
        let renames = self.devices[device].planned_names();
        if renames.is_empty() {
            return Ok(());
        }
        let is_renamed = rng.rand_range(0..4) != 0;
        let has_rule = rng.rand_range(0..3) != 0;
        let is_rule_first = rng.rand_range(0..2) == 0;
        for step in [is_rule_first, !is_rule_first] {
            let mut changed = self.disks[device].clone();
            if step && has_rule {
                changed.write_rule("*(conflict*", rng);
            } else if !step && is_renamed {
                for (old, new) in &renames {
                    if changed.get(new).is_none() {
                        changed.relocate(old, new);
                    }
                }
            }
            self.change_to(device, changed)?;
        }
        match rng.rand_range(0..3) {
            0 => self.kill(device),
            _ => Ok(()),
        }
    }

    fn change(&mut self, device: usize) -> Result<(), String> {
        let mut changed = self.disks[device].clone();
        let names = match (self.users.have_rules, self.users.have_all_rules) {
            (true, true) => &NAMES_WITH_ALL_RULES[..],
            (true, false) => &NAMES_WITH_RULES,
            (false, _) => &NAMES,
        };
        if self.is_wide {
            changed.change_widely(&mut self.rng);
        } else {
            changed.change(names, &mut self.rng);
        }
        self.change_to(device, changed)
    }

    fn change_to(&mut self, device: usize, changed: Disk) -> Result<(), String> {
        self.note_sent();
        let disk = &mut self.disks[device];
        let (old, new) = (disk.items(), changed.items());
        let (this, server) = (&self.devices[device], &self.server);
        let ignored = this.may_ignore(disk, server)?;
        // What is synced stays so until it moves.
        let stays_synced = |id, place: &_| {
            let is_there = old.get(&id).is_some_and(|item| item.place == *place);
            is_there && server.has(id) && !ignored.contains(&id)
        };
        let now = this.ignored_on(&changed, stays_synced, |_, place| this.stays(place))?;
        // If the answer to an upload got lost, the device does not know yet that this is synced.
        let is_known = |id, place: &_| stays_synced(id, place) && this.knows(id);
        let unknown = this.ignored_on(&changed, is_known, |_, place| this.stays(place))?;
        let switched = &(&now ^ &ignored) | &(&unknown - &now);
        // A folder that was left there comes back with the one around it, also if a rule matches it.
        let is_ignored = |id| ignored.contains(&id) && !this.has_left_folder(id);
        let is_deleted = |id: &FileId| server.had(*id) && !server.has(*id) && !is_ignored(*id);
        let deleted = old.keys().copied().filter(is_deleted).collect();
        if self.users.change(device, &old, &new, &switched, &deleted) {
            // It may have been the reason why a deleted folder came back.
            let is_same = |id, item: &Item| {
                let now: Option<&Item> = new.get(id);
                now.is_some_and(|now| now.place.0 == item.place.0)
            };
            let gone = old.iter().filter(|(id, item)| !is_same(id, item));
            let above = |id: &FileId| Some(old.get(id)?.place.0);
            let folders = gone.flat_map(|(id, _)| iter::successors(above(id), above));
            let is_back = |id: &FileId| server.has_returned(*id) || !crate::old(10) && self.users.is_overruled(*id);
            let returned: Ids = folders.filter(is_back).collect();
            self.users.returned.extend(returned);
            // All had it after the last pause, but this device does not know that, or has not compared the two
            // yet. So its computer went back, and it has made this conflict copy again. For the engine that is
            // another version.
            let changed_here = old.iter().filter(|&(id, item)| new.get(id) != Some(item));
            let made_again = changed_here.map(|(id, _)| *id);
            let settled = &self.users.settled;
            let is_new = |id| !this.knows(id) || (!crate::old(12) && self.has_gone_back && !this.is_synced(id));
            let made_again = made_again.filter(|id| settled.contains_key(id) && is_new(*id));
            self.users.disputed.extend(made_again.filter(|_| allows(2)));
            let names = now.iter().filter_map(|id| Some(&new.get(id)?.place.1));
            let on_detour = names.filter(|name| name.starts_with(DETOUR));
            self.users.names.extend(on_detour.cloned());
            // Out of there, it has its own name again.
            let is_out = |&(id, item): &(&FileId, &Item)| {
                let old = old.get(id).filter(|_| ignored.contains(id) && !now.contains(id));
                old.is_some_and(|old| old.place.0 != item.place.0)
            };
            for (_, item) in new.iter().filter(is_out) {
                if disk::is_on_detour(&item.place.1) {
                    self.users.names.remove(&item.place.1);
                }
            }
            for (id, item) in &old {
                if let Some(bytes) = &item.bytes
                    && new.get(id).is_none_or(|now| now.bytes != item.bytes)
                {
                    self.had.remove(bytes);
                    self.replaced.insert((device, *id, bytes.clone()));
                }
            }
            for (id, item) in &new {
                if let Some(bytes) = &item.bytes
                    && old.get(id).is_none_or(|old| old.bytes != item.bytes)
                {
                    // Nobody has replaced this version, even if an older one had the same bytes.
                    let is_other = |it: &(_, _, _)| it.1 != *id || it.2 != *bytes;
                    self.replaced.retain(is_other);
                }
            }
            if let Some(real) = &this.real {
                let result = real.change(disk, &changed);
                result.map_err(|error| format!("the user cannot do that: {error}"))?;
            }
            trace::log(|| format!("the user of {device} makes it: {}", changed.show()));
            *disk = changed;
        }
        Ok(())
    }

    fn pull(&mut self, device: usize, fault: Option<Fault>) -> Result<(), String> {
        self.devices[device].pull(&mut self.server, &mut self.kept, fault)
    }

    #[cfg(test)]
    fn sync_one(&mut self, device: usize) -> Result<bool, String> {
        self.step(device, None)
    }

    fn step(&mut self, device: usize, fault: Option<Fault>) -> Result<bool, String> {
        trace::log(|| format!("{device} does a step, {fault:?}"));
        if self.users.have_rules {
            // Its user may have deleted the other one by now, but the server does not know that yet.
            let in_the_way = self.devices[device].in_the_way(&self.disks[device]);
            self.users.collided.extend(in_the_way);
        }
        let is_planned = self.devices[device].start(
            &mut self.disks[device],
            &mut self.server,
            &mut self.kept,
            fault,
        )?;
        // What the rest of the step says about a folder is about its new id.
        self.change_ids(device)?;
        let is_done = !is_planned
            || self.devices[device].go_on(
                &mut self.disks[device],
                &mut self.server,
                &mut self.kept,
                &mut self.rng,
                fault,
            )?;
        for (id, bytes) in std::mem::take(&mut self.devices[device].had) {
            // Another user may have replaced or deleted the conflict copy of just that. The server can have
            // forgotten the copy since, and then nobody sends that. The file itself may still have to follow.
            let copy = first_copy(id, &bytes);
            let has_other = |disk: &Disk| {
                let mut items = disk.items().into_iter();
                items.any(|(other, item)| other != id && item.bytes.as_ref() == Some(&bytes))
            };
            let others = self.disks.iter().enumerate();
            let is_left = |disk: &Disk| if crate::old(13) { disk.has(&bytes) } else { has_other(disk) };
            let mut others = others.filter(|(other, disk)| *other != device && !is_left(disk));
            if !crate::old(8) && others.any(|(other, _)| self.replaced.contains(&(other, copy, bytes.clone()))) {
                continue;
            }
            // Another user may have replaced or deleted it already. The other device can still send that,
            // also after this one has sent it again.
            let others = self.devices.iter().zip(&self.disks).enumerate();
            let others = others.filter(|(other, (this, disk))| {
                let replaced = (*other, id, bytes.clone());
                let was_replaced = self.replaced.contains(&replaced) && !disk.has(&bytes) && !old(4);
                *other != device && (was_replaced || this.has_replaced(id, &bytes, disk))
            });
            let unsent = others.map(|(other, _)| (other, id, bytes.clone()));
            self.unsent.extend(unsent);
            self.had.insert(bytes);
        }
        self.change_ids(device)?;
        self.show();
        if fault == Some(Fault::Killed) {
            self.kill(device)?;
        }
        Ok(is_done)
    }

    fn kill(&mut self, device: usize) -> Result<(), String> {
        trace::log(|| format!("{device} is killed"));
        let created = self.devices[device].not_recorded.take();
        let items = self.disks[device].items();
        let created = created.and_then(|id| Some((id, items.get(&id)?)));
        self.users.not_recorded = created.map(|(id, item)| users::all_parts(id, item).into());
        while self.is_wide && self.rng.rand_range(0..3) == 0 {
            // It is killed again before it is done with starting.
            for _ in 0..self.rng.rand_range(0..3) {
                self.change(device)?;
            }
            self.devices[device].restart_halfway(&mut self.disks[device])?;
            self.change_ids(device)?;
        }
        // The user goes on while nothing runs.
        for _ in 0..self.rng.rand_range(0..4) {
            self.change(device)?;
        }
        self.users.not_recorded = None;
        self.devices[device].restart(&mut self.disks[device])?;
        self.change_ids(device)
    }

    fn change_ids(&mut self, device: usize) -> Result<(), String> {
        let new_ids = std::mem::take(&mut self.devices[device].new_ids);
        if !new_ids.is_empty() {
            let items = self.disks[device].items();
            // The rest is where the others have it, or about to be deleted here.
            let this = &self.devices[device];
            let is_only_here = |(id, item): &(&FileId, &Item)| !this.has_synced(**id, &item.place);
            let only_here = items.iter().filter(is_only_here);
            let only_here = only_here.map(|(id, _)| *id).collect();
            let users = &mut self.users;
            users.change_ids(&new_ids, &items, &only_here, &self.server);
        }
        let returning = std::mem::take(&mut self.devices[device].returning);
        if !old(6) && !returning.is_empty() {
            // Its user can delete it again before the next pause, but what made room keeps its new name.
            let this = &self.devices[device];
            let places = returning.iter().filter_map(|id| this.last_seen(*id));
            let places: BTreeSet<_> = places.collect();
            let items = self.disks[device].items().into_iter();
            let in_the_way =
                items.filter(|(id, item)| places.contains(&item.place) && !returning.contains(id));
            self.users.collided.extend(in_the_way.map(|(id, _)| id));
        }
        self.users.returned.extend(returning);
        for id in std::mem::take(&mut self.devices[device].overruled) {
            self.users.overrule(device, id);
        }
        for id in std::mem::take(&mut self.devices[device].revived) {
            if let Some(other) = self.server.deleted_by(id) {
                // It has a new number after every login, see `go_back`.
                self.users.overrule(other % self.devices.len(), id);
            }
        }
        Ok(())
    }

    /// A message arrives after others that were sent later.
    fn deliver_late(&mut self) -> Result<(), String> {
        let answer = self.server.deliver_late(&mut self.kept, &mut self.rng)?;
        answer.map_or(Ok(()), |answer| {
            // Nobody waits for it if that device has logged in again since.
            let mut devices = self.devices.iter_mut();
            let device = devices.find(|device| device.id == answer.device);
            device.map_or(Ok(()), |device| device.receive(&answer))
        })
    }

    /// One device syncs until it has nothing left to do. Returns how many operations it did.
    fn catch_up(&mut self, device: usize) -> Result<usize, String> {
        trace::log(|| format!("{device} catches up"));
        self.devices[device].is_full = false;
        let operations = self.sync_all(device, None)?;
        self.note_sent();
        self.users.synced(device);
        Ok(operations)
    }

    /// The same, but if something fails all the time, it does only what is possible.
    fn sync_all(&mut self, device: usize, fault: Option<Fault>) -> Result<usize, String> {
        self.devices[device].scan(&self.disks[device])?;
        self.pull(device, None)?;
        let files = self.disks[device].iter().count() + self.server.paths().len();
        let mut operations = 0;
        while self.step(device, fault)? {
            operations += 1;
            if operations > OPERATIONS_PER_FILE * files {
                return Err(format!("no end after {operations} operations"));
            }
        }
        Ok(operations)
    }

    /// Two users can have moved the same file to where it is ignored. Then these are two files, and
    /// nothing connects them any more.
    fn make_ids_unique(&mut self) -> Result<(), String> {
        let mut ids = Ids::new();
        for (device, disk) in self.devices.iter_mut().zip(&mut self.disks) {
            let left_out = device.may_ignore(disk, &self.server)?;
            for (id, item) in disk.items() {
                if item.bytes.is_some() && left_out.contains(&id) && !ids.insert(id) {
                    device.give_new_id(id, disk);
                }
            }
            if !device.new_ids.is_empty() {
                // Otherwise the next plan sees the old id, as if something else had that place by now.
                device.scan(disk)?;
            }
        }
        (0..self.devices.len()).try_for_each(|device| self.change_ids(device))
    }

    /// All users pause and everything is synced. Then every disk and the server must have
    /// exactly what the users want, and the server still every byte it ever accepted. If the users
    /// contradicted each other, all must have the same, with the latest version of every user.
    fn settle(&mut self) -> Result<(), String> {
        trace::log(|| "a pause".into());
        // In the first round everything gets to the server, in the second one to all devices. Then
        // something may no longer be ignored, and that can have rules again.
        let most_rounds = if self.users.have_rules { 6 } else { 2 };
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
            if rounds > most_rounds {
                return Err(format!("no end, {operations} operations in round {rounds}"));
            }
        }
        // Nobody waits for these any more, so nothing below may notice them.
        while self.server.has_late() {
            self.deliver_late()?;
        }
        self.make_ids_unique()?;
        self.check_names()?;
        let on_disk = self.disks.iter().flat_map(Disk::iter);
        let on_disk: BTreeSet<_> = on_disk.flat_map(|(_, entry)| &entry.bytes).collect();
        let mut latest = self.users.latest.iter();
        if let Some(bytes) = latest.find(|bytes| !on_disk.contains(bytes)) {
            return Err(format!("lost {bytes:?}, which nobody replaced or deleted"));
        }
        let (now, left) = self.check_devices()?;
        // How a conflict ends is up to the engine, but all devices have to agree on it.
        let has_gone_back = std::mem::take(&mut self.has_gone_back);
        let is_restored = std::mem::take(&mut self.is_restored);
        let is_disputed = has_gone_back || self.users.may_contradict;
        count(0, 1);
        self.devices.iter_mut().for_each(|it| it.went_back = false);
        if !std::mem::take(&mut self.users.contradicted) {
            count(1, 1);
            self.check_wanted(&now, &left)?;
        } else if is_disputed && !self.users.have_rules && !is_restored {
            count(2, 1);
            count(4, self.users.wanted.len());
            let wanted = self.users.wanted.keys();
            count(5, wanted.filter(|id| self.users.disputed.contains(id)).count());
            self.check_undisputed(&now, has_gone_back)?;
        } else {
            count(3, 1);
        }
        self.users.disputed.clear();
        self.users.disputed_before.clear();
        self.users.moves.clear();
        self.users.edits.clear();
        self.users.forget_deletions();
        self.users.known.extend(now.keys());
        self.users.settled.clone_from(&now);
        self.users.wanted = now;
        self.users.returned = left;
        self.users.collided.clear();
        let is_lost = |bytes: &&Vec<u8>| self.server.read(server::hash(bytes)) != Some(bytes);
        self.unsent.clear();
        self.replaced.clear();
        let had = std::mem::take(&mut self.had);
        let mut had = had.iter().filter(|bytes| !on_disk.contains(bytes));
        if let Some(bytes) = had.find(is_lost) {
            return Err(format!("lost {bytes:?}, which a device still had"));
        }
        if is_restored {
            // Nobody has the others any more.
            self.kept.retain(|bytes| !is_lost(&bytes));
        }
        match self.kept.iter().find(is_lost) {
            Some(bytes) => Err(format!("lost {bytes:?}")),
            None => Ok(()),
        }
    }

    /// Before anything else, because after a conflict all devices can agree on the name of a detour.
    /// If a user puts something on a detour where it is ignored, that is its name, also if it is not
    /// ignored any more.
    fn check_names(&self) -> Result<(), String> {
        for (device, disk) in self.devices.iter().zip(&self.disks) {
            let ignored = device.may_ignore(disk, &self.server)?;
            let is_chosen = |name| {
                let mut names = self.users.names.iter();
                names.any(|chosen| str::starts_with(name, chosen))
            };
            let mut on_detour = disk.iter().filter(|(path, _)| {
                let mut names = path.split('/');
                names.any(|name| name.contains(DETOUR) && !is_chosen(name))
            });
            if let Some((path, _)) = on_detour.find(|(_, entry)| !ignored.contains(&entry.id)) {
                return Err(format!("{path:?} has the name of a detour"));
            }
        }
        Ok(())
    }

    /// Every disk must have what the server has, and nothing else except for what is ignored there
    /// and the deleted folders that are left because of that. Returns everything without them, and them.
    fn check_devices(&self) -> Result<(Items, Ids), String> {
        let on_server = self.server.paths();
        let mut all = Items::new();
        let mut left = Ids::new();
        for (device, disk) in self.disks.iter().enumerate() {
            let items = disk.items();
            if disk.iter().count() != items.len() {
                return Err(format!("disk {device} has an id twice: {items:?}"));
            }
            let shared = disk.iter().filter(|(_, entry)| self.server.has(entry.id));
            let shared = shared.map(|(path, entry)| (path.to_string(), entry.bytes.as_deref()));
            let shared: BTreeMap<_, _> = shared.collect();
            if shared != on_server {
                return Err(format!(
                    "differ: disk {device} has {shared:?}, server {on_server:?}"
                ));
            }
            let ignored = self.devices[device].may_ignore(disk, &self.server)?;
            let mut with_folders = ignored.clone();
            for id in &ignored {
                let above = iter::successors(items.get(id), |item| items.get(&item.place.0));
                with_folders.extend(above.map(|item| item.place.0));
            }
            for (id, item) in items {
                if self.server.has(id) || ignored.contains(&id) && !self.is_left(id, &item) {
                    if let Some(other) = all.insert(id, item.clone())
                        && other != item
                    {
                        return Err(format!("differ: {id:?} is {item:?} and {other:?}"));
                    }
                } else if with_folders.contains(&id) {
                    left.insert(id);
                } else {
                    return Err(format!("disk {device} does not sync {item:?}"));
                }
            }
        }
        Ok((all, left))
    }

    /// Whether this is a folder that is deleted on the server. It may be left on a disk because of
    /// what is ignored in it, and goes as soon as nothing is.
    fn is_left(&self, id: FileId, item: &Item) -> bool {
        item.bytes.is_none() && !self.server.has(id) && self.server.had(id)
    }

    /// `now`, which is on the disks, must be exactly what the users want. `left` is still on a disk only
    /// because of what is ignored in it.
    fn check_wanted(&self, now: &Items, left: &Ids) -> Result<(), String> {
        let mut wanted = self.users.wanted.clone();
        wanted.retain(|id, _| !left.contains(id));
        // A deleted folder comes back if its user put something in it that is not ignored, or if
        // something in it is not ignored any more, which can be a folder that was left as well.
        // Whether that is so depends on the rules.
        let shared = wanted.keys().chain(&self.users.returned);
        let shared = shared.filter(|id| self.server.has(**id));
        let above = |id: &FileId| Some(now.get(id)?.place.0);
        let folders = shared.flat_map(|id| iter::successors(above(id), above));
        let mut returned: Ids = folders.filter(|id| !wanted.contains_key(id)).collect();
        returned.extend(&self.users.returned);
        let taken = returned.iter().filter_map(|id| Some(&now.get(id)?.place));
        let taken: BTreeSet<_> = taken.collect();
        for &id in &returned {
            match now.get(&id) {
                Some(item) => wanted.insert(id, item.clone()),
                None => wanted.remove(&id),
            };
        }
        let is_same = |(id, item): (&FileId, &Item)| {
            now.get(id).is_some_and(|now| {
                // An ignored file may have to make room for one that is not, and may be synced later.
                // A deleted folder that comes back may have been faster than a new one.
                let may_make_room = self.users.collided.contains(id) || taken.contains(&item.place);
                let made_room = now.place.0 == item.place.0 && now.place.1.contains("(conflict");
                // If its user moved it while it was on a detour, the engine may give it its own name back.
                let was_on_detour =
                    now.place.0 == item.place.0 && disk::is_on_detour(&item.place.1) && allows(6);
                (now.place == item.place || may_make_room && made_room || was_on_detour)
                    && now.bytes == item.bytes
            })
        };
        let mut ids = wanted.keys().chain(now.keys());
        match ids.find(|id| !wanted.get_key_value(id).is_some_and(is_same)) {
            Some(id) => {
                let (now, wanted) = (now.get(id), wanted.get(id));
                Err(format!("differ: disks have {now:?}, users want {wanted:?}"))
            }
            None => Ok(()),
        }
    }

    /// Users who contradict each other about one file still agree on all others.
    fn check_undisputed(&self, now: &Items, has_gone_back: bool) -> Result<(), String> {
        let Users {
            wanted,
            disputed,
            disputed_before,
            known,
            edits,
            ..
        } = &self.users;
        for (id, wanted) in wanted.iter().filter(|(id, _)| !disputed.contains(id)) {
            let is_same = now.get(id).is_some_and(|now| {
                // What is disputed can have its name.
                let made_room = now.place.0 == wanted.place.0 && now.place.1.contains("(conflict");
                now.bytes == wanted.bytes && (now.place == wanted.place || made_room)
            });
            if !is_same && !(allows(0) && self.users.is_undone(*id, now)) {
                let now = now.get(id);
                return Err(format!(
                    "nobody disputes {id:?}: disks have {now:?}, users want {wanted:?}"
                ));
            }
        }
        // A computer that went back also brings back what users deleted since then: conflict copies that it
        // makes again, and what is in a folder that it moves again. Which of that is right depends on more
        // than what is known here.
        if has_gone_back {
            return Ok(());
        }
        // If a deleted folder stays because somebody moved it, so does everything in it. No device can
        // know that a user had deleted some of that before.
        let place = |id: &FileId| now.get(id).map(|item| &item.place);
        let is_moved = |id: &FileId| {
            let is_new_place = place(id) != self.users.settled.get(id).map(|item| &item.place);
            let is_disputed = disputed.contains(id) || disputed_before.contains(id);
            place(id).is_some() && is_disputed && is_new_place
        };
        let above =
            |id: &FileId| iter::successors(place(id).map(|it| it.0), |id| Some(place(id)?.0));
        // It also comes back if something in it stays.
        let is_deleted = |id: &FileId| known.contains(id) && !wanted.contains_key(id);
        let stays = now
            .keys()
            .filter(|id| !is_deleted(id) || disputed.contains(id));
        let needed: Ids = stays.flat_map(above).collect();
        // The id of a copy follows from that of the file and its content. If something has that id already, it is
        // the next free one. So a copy can only be of a file if everything in between is or was taken.
        let is_taken = |id: FileId| {
            let is_known = known.contains(&id) || disputed.contains(&id);
            is_known || now.contains_key(&id) || self.server.had(id)
        };
        // The files that this can be a copy of, and before them the last known one with an id this close.
        let sources = |copy: &FileId, item: &Item| {
            let bytes = item.bytes.as_ref()?;
            let [half, _] = *server::hash(bytes).0.as_chunks::<16>().0 else {
                return None;
            };
            let first = copy.0.wrapping_sub(u128::from_le_bytes(half));
            let range = FileId(first.saturating_sub(1 << 32))..=FileId(first);
            let is_source = |id: &FileId| {
                let mut before = 1..=first - id.0;
                before.all(|before| is_taken(FileId(copy.0.wrapping_sub(before))))
            };
            let files = known.range(range);
            let last = *files.clone().next_back()?;
            Some((last, files.copied().filter(is_source).collect::<Ids>()))
        };
        // If a copy is gone, and the same version is in conflict again, the new copy has the id of the old one.
        // If it was still there at the last pause, somebody has to have saved that version since.
        let is_made_again = |id: &FileId, item: &Item| {
            let was_gone = !self.users.settled.contains_key(id);
            let is_saved = |file: &FileId| {
                self.server.has_returned(*id) && edits.contains(&(*file, item.bytes.clone()))
            };
            let is_reason = |file: &FileId| {
                disputed.contains(file) && (was_gone || !old(0) && is_saved(file))
            };
            sources(id, item).is_some_and(|(_, files)| files.iter().any(is_reason))
        };
        let mut back = now.iter().filter(|&(id, item)| {
            let is_reason_known =
                disputed.contains(id) || needed.contains(id) || self.users.is_overruled(*id);
            is_deleted(id)
                && !is_reason_known
                && !above(id).any(|id| is_moved(&id))
                && !is_made_again(id, item)
        });
        if let Some((id, item)) = back.next() {
            return Err(format!("{id:?} came back, nobody disputes it: {item:?}"));
        }
        for (copy, item) in now.iter().filter(|(id, _)| !known.contains(id)) {
            if let Some((id, files)) = sources(copy, item)
                && files.is_disjoint(disputed)
            {
                return Err(format!(
                    "nobody disputes {id:?}, but {item:?} is a copy of it"
                ));
            }
        }
        Ok(())
    }
}

/// Where `id` is in `tree`, from the root.
fn path(tree: &Tree, id: FileId) -> String {
    tree.names(id).join("/")
}

#[cfg(test)]
mod tests {
    use rustix::time::{ClockId, clock_gettime};

    use super::{disk::Entry, *};

    /// Changes the disk of the first device, which its user may always do here.
    fn change(world: &mut World, change: impl Fn(&mut Disk, &mut Rand64)) {
        change_on(world, 0, change);
    }

    fn change_on(world: &mut World, device: usize, change: impl Fn(&mut Disk, &mut Rand64)) {
        let old = world.disks[device].items();
        change(&mut world.disks[device], &mut world.rng);
        let (new, none) = (world.disks[device].items(), Ids::new());
        assert!(world.users.change(device, &old, &new, &none, &none));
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

    /// Both devices agree on something that no user did, and only one computer went back. That is no reason
    /// for anything about this file.
    #[test]
    fn catches_what_nobody_disputes_after_a_computer_went_back() {
        let mut world = World::new(Engine::default(), 2, Rand64::new(0));
        change(&mut world, |disk, rng| disk.write("a".into(), rng));
        world.settle().unwrap();
        world.take_snapshot(1);
        world.go_back(1).unwrap();
        world.disks[0].relocate("a", "b");
        let result = world.settle();
        assert!(result.is_err_and(|violation| violation.contains("nobody disputes")));
    }

    /// A computer that went back can still have what is deleted everywhere else, and its user renames the folder
    /// of that. Then nobody can say whether it comes back.
    #[test]
    fn what_only_a_computer_that_went_back_still_has_may_be_gone() {
        let mut world = World::new(Engine::default(), 2, Rand64::new(0));
        change(&mut world, |disk, rng| {
            disk.create("d".into(), None, rng);
            disk.create("d/a".into(), Some(b"a".into()), rng);
        });
        world.settle().unwrap();
        // Its user did that long ago, but the device sends it once more.
        let id = world.disks[0].get("d/a").unwrap().id;
        world.users.wanted.remove(&id);
        world.users.latest.clear();
        world.disks[0].remove("d/a");
        world.catch_up(0).unwrap();
        (world.users.contradicted, world.has_gone_back) = (true, true);
        let mut changed = world.disks[1].clone();
        changed.relocate("d", "e");
        world.change_to(1, changed).unwrap();
        assert_eq!(world.settle(), Ok(()));
        assert!(world.disks[1].get("e/a").is_none());
    }

    /// A computer goes back and sends a new name once more that its user had undone. Then the other one goes
    /// back to before that, and its user gives the file a third name. Only one of them can stay.
    #[test]
    fn what_a_computer_that_went_back_sends_again_can_contradict_another_user() {
        let mut world = World::new(Engine::default(), 2, Rand64::new(0));
        world.users.may_contradict = true;
        change(&mut world, |disk, rng| disk.write("a".into(), rng));
        world.settle().unwrap();
        change_on(&mut world, 1, |disk, _| disk.relocate("a", "b"));
        world.take_snapshot(1);
        change_on(&mut world, 1, |disk, _| disk.relocate("b", "a"));
        world.settle().unwrap();
        // Then it has heard of both changes.
        world.catch_up(0).unwrap();
        world.take_snapshot(0);
        world.go_back(1).unwrap();
        world.settle().unwrap();
        world.go_back(0).unwrap();
        change(&mut world, |disk, _| disk.relocate("a", "c"));
        assert_eq!(world.settle(), Ok(()));
        assert!(world.disks[0].get("b").is_some());
    }

    /// A folder has its old name again on a computer that went back, and the device sends that. Another user has
    /// put something in it, which is no contradiction, so that has to be there in the end.
    #[test]
    fn what_a_computer_that_went_back_sends_again_contradicts_nothing_else() {
        let mut world = World::new(Engine::default(), 2, Rand64::new(0));
        change(&mut world, |disk, rng| disk.create("a".into(), None, rng));
        world.take_snapshot(0);
        world.settle().unwrap();
        change(&mut world, |disk, _| disk.relocate("a", "b"));
        world.catch_up(0).unwrap();
        world.go_back(0).unwrap();
        change_on(&mut world, 1, |disk, rng| {
            disk.create("a/x".into(), Some(b"1".into()), rng);
        });
        assert_eq!(world.settle(), Ok(()));
        assert!(world.disks[0].has(b"1"));
    }

    /// The answer to an upload got lost, so the device does not know that the folder is synced, and its user
    /// makes a rule for it. What they had moved in there counts as deleted, which contradicts an edit.
    #[test]
    fn what_is_in_a_folder_that_was_sent_without_an_answer_may_count_as_deleted() {
        let mut world = World::new(Engine::default(), 2, Rand64::new(0));
        (world.users.have_rules, world.users.may_contradict) = (true, true);
        change(&mut world, |disk, rng| disk.write("a".into(), rng));
        world.settle().unwrap();
        change(&mut world, |disk, rng| {
            disk.create("d".into(), None, rng);
            disk.relocate("a", "d/a");
        });
        world.devices[0].scan(&world.disks[0]).unwrap();
        world.step(0, Some(Fault::AnswerLost)).unwrap();
        change_on(&mut world, 1, |disk, rng| disk.write("a".into(), rng));
        assert!(!world.users.contradicted);
        let mut changed = world.disks[0].clone();
        changed.write_rule("d", &mut world.rng);
        world.change_to(0, changed).unwrap();
        assert!(world.users.contradicted);
    }

    /// The computer goes back to before its `a` was sent, so that gets a new id and a conflict name. When it
    /// goes back again, the server has had that file, so it still has to be there.
    #[test]
    fn catches_the_loss_of_what_got_a_new_id() {
        for is_lost in [false, true] {
            let mut world = World::new(Engine::default(), 2, Rand64::new(0));
            let put = |disk: &mut Disk, id, bytes: &str| {
                let bytes = Some(bytes.into());
                disk.put("a".into(), Entry { id, bytes });
            };
            change(&mut world, |disk, _| put(disk, FileId(1 << 100), "old"));
            world.take_snapshot(0);
            world.settle().unwrap();
            change(&mut world, |disk, _| put(disk, FileId(1 << 100), "new"));
            world.settle().unwrap();
            world.go_back(0).unwrap();
            world.settle().unwrap();
            let id = world.disks[1].get("a (conflict)").unwrap().id;
            world.go_back(0).unwrap();
            if is_lost {
                world.disks[1].remove("a (conflict)");
            }
            let message = format!("nobody disputes {id:?}: disks have None");
            let is_noticed = world.settle().is_err_and(|it| it.starts_with(&message));
            assert_eq!(is_noticed, is_lost);
        }
    }

    /// The computer goes back to just before it made a conflict copy that the server has by now. It makes the
    /// copy again, and its user edits that before the device hears of the other one. So both versions stay.
    #[test]
    fn a_copy_that_is_made_again_can_be_edited_before_it_is_synced() {
        let mut world = World::new(Engine::default(), 2, Rand64::new(0));
        world.users.may_contradict = true;
        let put = |disk: &mut Disk, path: &str, bytes: &str| {
            let id = disk.get(path).unwrap().id;
            let bytes = Some(bytes.into());
            disk.put(path.into(), Entry { id, bytes });
        };
        change(&mut world, |disk, rng| {
            disk.create("a".into(), Some("old".into()), rng);
        });
        world.settle().unwrap();
        change(&mut world, |disk, _| put(disk, "a", "first"));
        world.catch_up(0).unwrap();
        change_on(&mut world, 1, |disk, _| put(disk, "a", "second"));
        world.devices[1].scan(&world.disks[1]).unwrap();
        world.pull(1, None).unwrap();
        world.take_snapshot(1);
        world.settle().unwrap();

        world.go_back(1).unwrap();
        world.sync_one(1).unwrap();
        let mut changed = world.disks[1].clone();
        put(&mut changed, "a (conflict)", "third");
        world.change_to(1, changed).unwrap();
        assert_eq!(world.settle(), Ok(()));
        let expected = [
            "a=first",
            "a (conflict)=second",
            "a (conflict) (conflict)=third",
        ];
        assert_eq!(ignored::on_server(&world), ignored::paths(&expected));
    }

    /// The first user puts `a` into `b`. The second one has put `c` into `d`, then `b` into `c`, and `d` into
    /// `a`. The first and the third of these moves have nothing to do with each other, but all four together
    /// are a circle. Which one is undone depends on the ids. A second one must not be.
    #[test]
    fn one_move_of_a_circle_may_be_undone_although_nobody_disputes_it() {
        for (is_wrong, seed) in ignored::with_seeds([false, true]) {
            let mut world = World::new(Engine::default(), 2, Rand64::new(seed));
            world.users.may_contradict = true;
            change(&mut world, |disk, rng| {
                for path in ["a", "b", "c", "d"] {
                    disk.create(path.into(), None, rng);
                }
            });
            world.settle().unwrap();
            for (from, to) in [("c", "d/c"), ("b", "d/c/b"), ("d", "a/d")] {
                change_on(&mut world, 1, |disk, _| disk.relocate(from, to));
            }
            change(&mut world, |disk, _| disk.relocate("a", "b/a"));
            if is_wrong {
                // As an engine would leave it that undoes two of them.
                world.disks[1].relocate("a/d/c", "c");
                world.disks[1].relocate("c/b", "b");
            }
            let result = world.settle();
            if is_wrong {
                assert!(result.is_err_and(|violation| violation.contains("nobody disputes")));
            } else {
                assert_eq!(result, Ok(()));
                let mut paths = world.disks[0].iter().map(|(path, _)| path);
                assert!(paths.any(|path| path.split('/').count() == 4));
            }
        }
    }

    /// The first user puts `a` into `t`, `q` into `x`, which is in `a`, and `t` into `p`. The second one puts `p`
    /// into `q`, so the first device undoes one of its moves. The third one has put `x` into `p`, which is a
    /// circle even without that, so its device undoes this too. If the first one was `a`, nobody disputes it.
    #[test]
    fn two_devices_may_undo_a_move_each() {
        let mut is_rare = false;
        for seed in 0..32 {
            let mut world = World::new(Engine::default(), 3, Rand64::new(seed));
            world.users.may_contradict = true;
            change(&mut world, |disk, rng| {
                for path in ["a", "a/x", "p", "q", "t"] {
                    disk.create(path.into(), None, rng);
                }
            });
            world.settle().unwrap();
            for (from, to) in [("a", "t/a"), ("q", "t/a/x/q"), ("t", "p/t")] {
                change(&mut world, |disk, _| disk.relocate(from, to));
            }
            change_on(&mut world, 1, |disk, _| disk.relocate("p", "q/p"));
            change_on(&mut world, 2, |disk, _| disk.relocate("a/x", "p/x"));
            world.catch_up(1).unwrap();
            assert_eq!(world.settle(), Ok(()), "seed {seed}");
            is_rare |= world.disks[0].get("a/x/q/p/t").is_some();
        }
        assert!(is_rare);
    }

    /// A user deletes a conflict copy, and before the next pause the same version is in conflict again. So the
    /// device makes the same copy again. If it was another version, the old copy must not come back.
    #[test]
    fn a_copy_comes_back_only_with_its_version() {
        for (version, is_wrong) in [("second", false), ("fourth", true)] {
            let mut world = World::new(Engine::default(), 2, Rand64::new(0));
            world.users.may_contradict = true;
            let edit = |world: &mut World, device, bytes: &str| {
                change_on(world, device, |disk, _| {
                    let id = disk.get("a").unwrap().id;
                    let bytes = Some(bytes.into());
                    disk.put("a".into(), Entry { id, bytes });
                });
            };
            change(&mut world, |disk, rng| {
                disk.create("a".into(), Some("old".into()), rng);
            });
            world.settle().unwrap();
            edit(&mut world, 0, "first");
            edit(&mut world, 1, "second");
            world.settle().unwrap();
            let copy = world.disks[0].get("a (conflict)").unwrap().clone();
            change(&mut world, |disk, _| drop(disk.remove("a (conflict)")));
            world.catch_up(0).unwrap();
            world.catch_up(1).unwrap();
            edit(&mut world, 0, "third");
            edit(&mut world, 1, version);
            if is_wrong {
                world.disks[1].put("a (conflict)".into(), copy.clone());
            }
            let result = world.settle();
            if is_wrong {
                assert!(result.is_err_and(|violation| violation.contains("came back")));
            } else {
                assert_eq!(result, Ok(()));
                assert_eq!(world.disks[0].get("a (conflict)"), Some(&copy));
            }
        }
    }

    /// One user does something in `a/b`. Before that arrives, the other one deletes `a/b`, and then `a`. So
    /// both come back, no matter who syncs first. But then the first one deletes `a/b` too. Nobody knows that
    /// `a` was only there because of that, so it stays, unless one of them deletes it after that.
    #[test]
    fn a_folder_that_came_back_may_stay_without_the_reason() {
        type Change = fn(&mut Disk, &mut Rand64);
        let delete_inner: Change = |disk, _| {
            for path in ["a/b/new", "a/b/x", "a/b/y", "a/b"] {
                disk.remove(path);
            }
        };
        let delete_outer: Change = |disk, _| drop(disk.remove("a"));
        let reasons: [Change; 3] = [
            |disk, rng| disk.create("a/b/new".into(), Some(b"3".into()), rng),
            |disk, _| {
                let id = disk.get("a/b/x").unwrap().id;
                let bytes = Some(b"3".into());
                disk.put("a/b/x".into(), Entry { id, bytes });
            },
            |disk, _| disk.relocate("y", "a/b/y"),
        ];
        // The second device is the one that brings them back. If a computer has gone back to a snapshot before,
        // its device has another number.
        let users = [(0, 1, false), (1, 0, false), (1, 0, true)];
        for (reason, (user, other, has_gone_back)) in
            reasons.iter().flat_map(|it| users.map(|users| (it, users)))
        {
            for (deleted_again_by, comes_back) in [
                (None, false),
                (Some(0), false),
                (Some(0), true),
                (Some(1), false),
                (Some(1), true),
            ] {
                let mut world = World::new(Engine::default(), 2, Rand64::new(0));
                world.users.may_contradict = true;
                change_on(&mut world, 0, |disk, rng| {
                    disk.create("a".into(), None, rng);
                    disk.create("a/b".into(), None, rng);
                    disk.create("a/b/x".into(), Some(b"1".into()), rng);
                    disk.create("y".into(), Some(b"2".into()), rng);
                });
                world.settle().unwrap();
                if has_gone_back {
                    world.take_snapshot(other);
                    world.go_back(other).unwrap();
                    world.settle().unwrap();
                }
                let outer = world.disks[0].get("a").cloned().unwrap();
                change_on(&mut world, user, reason);
                change_on(&mut world, other, delete_inner);
                change_on(&mut world, other, delete_outer);
                world.catch_up(0).unwrap();
                world.devices[1].scan(&world.disks[1]).unwrap();
                world.pull(1, None).unwrap();
                world.devices[1].prepare(&mut world.disks[1]).unwrap();
                world.change_ids(1).unwrap();
                change_on(&mut world, user, delete_inner);
                if let Some(device) = deleted_again_by {
                    for device in [0, 1, 0] {
                        world.catch_up(device).unwrap();
                    }
                    change_on(&mut world, device, delete_outer);
                    if comes_back {
                        // As a wrong engine could do it.
                        world.catch_up(device).unwrap();
                        world.disks[device].put("a".into(), outer.clone());
                        let violation = world.settle().unwrap_err();
                        assert!(violation.contains("came back"), "{violation}");
                        continue;
                    }
                }
                world.settle().unwrap();
                let stays = world.disks[0].get("a") == Some(&outer);
                assert_eq!(stays, deleted_again_by.is_none());
            }
        }
    }

    /// Both users move `y`, so it goes to where the server has it. The first one moves it to `a/b`, but that is
    /// no reason for `a` to stay when the other one deletes `a/b`, and then `a`.
    #[test]
    fn a_move_that_loses_brings_no_folder_back() {
        for comes_back in [false, true] {
            let mut world = World::new(Engine::default(), 2, Rand64::new(0));
            world.users.may_contradict = true;
            change_on(&mut world, 0, |disk, rng| {
                disk.create("a".into(), None, rng);
                disk.create("a/b".into(), None, rng);
                disk.create("y".into(), Some(b"1".into()), rng);
            });
            world.settle().unwrap();
            let outer = world.disks[0].get("a").cloned().unwrap();
            change_on(&mut world, 0, |disk, _| disk.relocate("y", "a/b/y"));
            change_on(&mut world, 1, |disk, _| disk.relocate("y", "z"));
            for path in ["a/b", "a"] {
                change_on(&mut world, 1, |disk, _| drop(disk.remove(path)));
            }
            world.catch_up(1).unwrap();
            world.catch_up(0).unwrap();
            assert!(world.disks[0].get("a").is_none());
            if comes_back {
                // As a wrong engine could do it.
                world.disks[0].put("a".into(), outer);
            }
            let result = world.settle();
            let is_noticed = result.is_err_and(|violation| violation.contains("came back"));
            assert_eq!(is_noticed, comes_back);
        }
    }

    /// One user gives `a` another name. Before that arrives, the other one moves `a/x` out of `a` and deletes
    /// `a`, and then `x`. So `a` stays with everything in it, even if it has its old name again by then, unless
    /// one of them deletes `a/x` after that.
    #[test]
    fn what_was_in_a_moved_folder_stays_if_the_folder_is_moved_back() {
        let cases = [
            (None, false),
            (Some(0), false),
            (Some(0), true),
            (Some(1), false),
            (Some(1), true),
        ];
        // The second name only looks like that of a detour.
        let cases = ["b", CHOSEN_DETOUR].map(|name| cases.map(|case| (name, case)));
        for (name, (deleted_again_by, comes_back)) in cases.into_iter().flatten() {
            let mut world = World::new(Engine::default(), 2, Rand64::new(0));
            world.users.may_contradict = true;
            world.users.names.insert(CHOSEN_DETOUR.into());
            change_on(&mut world, 0, |disk, rng| {
                disk.create("a".into(), None, rng);
                disk.create("a/x".into(), Some(b"1".into()), rng);
            });
            world.settle().unwrap();
            let file = world.disks[0].get("a/x").cloned().unwrap();
            change_on(&mut world, 0, |disk, _| disk.relocate("a", name));
            world.catch_up(0).unwrap();
            change_on(&mut world, 1, |disk, _| disk.relocate("a/x", "x"));
            change_on(&mut world, 1, |disk, _| drop(disk.remove("a")));
            change_on(&mut world, 0, |disk, _| disk.relocate(name, "a"));
            change_on(&mut world, 1, |disk, _| drop(disk.remove("x")));
            if let Some(device) = deleted_again_by {
                for device in [1, 0, 1] {
                    world.catch_up(device).unwrap();
                }
                change_on(&mut world, device, |disk, _| drop(disk.remove("a/x")));
                if comes_back {
                    // As a wrong engine could do it.
                    world.catch_up(device).unwrap();
                    world.disks[device].put("a/x".into(), file);
                    let violation = world.settle().unwrap_err();
                    assert!(violation.contains("came back"), "{violation}");
                    continue;
                }
            }
            // The second device is the first one to sync.
            world.catch_up(1).unwrap();
            world.settle().unwrap();
            let stays = world.disks[0].get("a/x") == Some(&file);
            assert_eq!(stays, deleted_again_by.is_none());
        }
    }

    /// Two copies of the same version have ids that follow each other. Two users edit one of them, so there is a
    /// copy of that. But one of another file needs a reason too, also if it is the other one of the two.
    #[test]
    fn a_copy_is_of_one_of_the_files_with_an_id_this_close() {
        let first = 1 << 100;
        let ids = [("a", first), ("b", first + 1), ("c", 1 << 110)];
        let id_of = |path: &str| ids.iter().find(|it| it.0 == path).unwrap().1;
        let put = |disk: &mut Disk, path: &str, bytes: &str| {
            let (id, bytes) = (FileId(id_of(path)), Some(bytes.into()));
            disk.put(path.into(), Entry { id, bytes });
        };
        let without = ["a", "b", "c"].map(|edited| (edited, None));
        let with = [("c", "a"), ("b", "a"), ("a", "b")];
        let with = with.map(|(edited, copied)| (edited, Some(copied)));
        for (edited, copied) in without.into_iter().chain(with) {
            let mut world = World::new(Engine::default(), 2, Rand64::new(0));
            world.users.may_contradict = true;
            change(&mut world, |disk, _| {
                ids.iter().for_each(|(path, _)| put(disk, path, path));
            });
            world.settle().unwrap();
            for (device, bytes) in [(0, "first"), (1, "second")] {
                change_on(&mut world, device, |disk, _| put(disk, edited, bytes));
            }
            if let Some(copied) = copied {
                // As a wrong engine could make it.
                let bytes = b"third".to_vec();
                let [half, _] = *server::hash(&bytes).0.as_chunks::<16>().0 else {
                    unreachable!();
                };
                let id = FileId(id_of(copied).wrapping_add(u128::from_le_bytes(half)));
                let bytes = Some(bytes);
                world.disks[0].put("copy".into(), Entry { id, bytes });
            }
            let result = world.settle();
            let is_noticed = result.is_err_and(|violation| violation.contains("is a copy of it"));
            assert_eq!(is_noticed, copied.is_some(), "{edited}, {copied:?}");
        }
    }

    /// A copy was deleted, and then the same version is in conflict again. So there is a copy with the same id
    /// again. But without a conflict about that file it must not come back.
    #[test]
    fn a_deleted_copy_may_only_be_made_again_if_there_is_a_conflict_again() {
        for (edited, is_wrong) in [("a", false), ("b", true)] {
            let mut world = World::new(Engine::default(), 2, Rand64::new(0));
            world.users.may_contradict = true;
            change(&mut world, |disk, rng| {
                for path in ["a", "b"] {
                    disk.create(path.into(), Some(path.into()), rng);
                }
            });
            world.settle().unwrap();
            let edit = |world: &mut World, path: &str, first: &str| {
                for (device, bytes) in [(0, first), (1, "same")] {
                    change_on(world, device, |disk, _| {
                        let id = disk.get(path).unwrap().id;
                        let bytes = Some(bytes.into());
                        disk.put(path.into(), Entry { id, bytes });
                    });
                }
            };
            edit(&mut world, "a", "first");
            world.catch_up(0).unwrap();
            world.settle().unwrap();
            let copy = world.disks[0].get("a (conflict)").cloned().unwrap();
            change(&mut world, |disk, _| drop(disk.remove("a (conflict)")));
            world.settle().unwrap();
            edit(&mut world, edited, "second");
            world.catch_up(0).unwrap();
            if is_wrong {
                // As a wrong engine could do it.
                world.disks[0].put("a (conflict)".into(), copy.clone());
            }
            let result = world.settle();
            if is_wrong {
                let violation = result.unwrap_err();
                assert!(violation.contains("came back"), "{violation}");
            } else {
                assert_eq!(result, Ok(()));
                assert_eq!(world.disks[0].get("a (conflict)"), Some(&copy));
            }
        }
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
        // The same file, edited on both sides. Two files. Two files with the same id, as after one was out of
        // the sync: the second one gets a new id first, and for that the device looks at the disk again.
        let files = [(true, 1), (false, 2), (false, 1)];
        let cases = files
            .into_iter()
            .flat_map(|it| [(it, take_name, true), (it, move_away, false)]);
        for ((is_same_file, second), new, takes_name) in cases {
            let mut world = World::new(Engine::default(), 2, Rand64::new(0));
            if is_same_file {
                let (id, bytes) = (FileId(1), Some(b"old".into()));
                world.disks[0].put("a".into(), Entry { id, bytes });
                world.catch_up(0).unwrap();
                world.catch_up(1).unwrap();
            }
            for (device, id, bytes) in [(0usize, 1, "first"), (1, second, "second")] {
                let (id, bytes) = (FileId(id), Some(bytes.into()));
                world.disks[device].put("a".into(), Entry { id, bytes });
            }
            world.catch_up(0).unwrap();
            world.devices[1].scan(&world.disks[1]).unwrap();
            world.pull(1, None).unwrap();
            new(&mut world.disks[1], &mut world.rng);
            let before = world.disks[1].clone();
            world.sync_one(1).unwrap();
            if is_same_file || second == 2 {
                assert!(world.disks[1].iter().eq(before.iter()));
            }
            world.catch_up(1).unwrap();
            assert!(world.disks[1].has(b"first") && world.disks[1].has(b"second"));
            if takes_name {
                let new = world.disks[1].get("a (conflict)");
                assert_eq!(new.and_then(|new| new.bytes.as_deref()), Some(&b"new"[..]));
            } else if !is_same_file {
                // Its user moved it, and it is another file than the one that came.
                let moved = world.disks[1].get("new");
                assert_eq!(
                    moved.and_then(|it| it.bytes.as_deref()),
                    Some(&b"second"[..])
                );
            }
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

    /// It has no bytes that could be missing, so only what the users want shows it.
    #[test]
    fn catches_the_loss_of_an_empty_folder() {
        let mut world = World::new(Engine::default(), 2, Rand64::new(0));
        change(&mut world, |disk, _| put(disk, 1, "a", None));
        world.settle().unwrap();
        // Not by its user.
        world.disks[0].remove("a");
        let result = world.settle();
        assert!(result.is_err_and(|violation| violation.contains("differ")));
    }

    /// The file has its bytes, but a program that needs it no longer finds it. Nothing was in its place,
    /// or only what its user has replaced with it.
    #[test]
    fn catches_a_conflict_name_without_a_conflict() {
        for (path, is_replaced) in [("secret", false), ("a", true)] {
            let mut world = World::new(Engine::default(), 1, Rand64::new(0));
            world.users.have_rules = true;
            change(&mut world, |disk, _| {
                put(disk, 1, ".gitignore", Some("secret*"));
                put(disk, 2, path, Some("1"));
            });
            world.settle().unwrap();
            if is_replaced {
                change(&mut world, |disk, _| put(disk, 3, path, Some("2")));
            }
            world.step(0, Some(Fault::RequestLost)).unwrap();
            // Not by its user.
            world.disks[0].relocate(path, &format!("{path} (conflict)"));
            let result = world.settle();
            assert!(result.is_err_and(|violation| violation.contains("differ")));
        }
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

    /// Many programs save a file by putting a new one in its place, and some keep the old one with
    /// another name. The server always has one of them, so nobody gets a deletion alone, however long
    /// the first device is offline. A disk has none for one step, and that must not wait for others.
    #[test]
    fn what_replaces_a_file_does_not_wait_for_others() {
        type Save = fn(&mut Disk, &mut Rand64);
        let saves: [Save; 3] = [
            |disk, rng| {
                disk.remove("a");
                disk.create("a".into(), Some(b"new".into()), rng);
            },
            |disk, rng| {
                disk.relocate("a", "a~");
                disk.create("a".into(), Some(b"new".into()), rng);
            },
            // This one was synced already before it was finished.
            |disk, _| {
                disk.remove("a");
                disk.relocate("a.tmp", "a");
            },
        ];
        for (save, seed) in (0..saves.len()).flat_map(|save| (0..8).map(move |seed| (save, seed))) {
            let mut world = World::new(Engine::default(), 2, Rand64::new(seed));
            change(&mut world, |disk, rng| {
                put(disk, 1, "a", Some("old"));
                disk.create("a.tmp".into(), Some(b"new".into()), rng);
            });
            world.settle().unwrap();
            change(&mut world, |disk, rng| {
                saves[save](disk, rng);
                for file in 0..30 {
                    disk.create(file.to_string(), Some(b"new".into()), rng);
                }
            });
            world.devices[0].scan(&world.disks[0]).unwrap();
            while world.sync_one(0).unwrap() {
                let is_there = world.server.paths().contains_key("a");
                assert!(is_there, "save {save}, seed {seed}");
            }
            world.devices[1].scan(&world.disks[1]).unwrap();
            world.pull(1, None).unwrap();
            let mut steps_without = 0;
            while world.sync_one(1).unwrap() {
                steps_without += usize::from(world.disks[1].get("a").is_none());
            }
            assert!(
                steps_without <= 1,
                "save {save}, seed {seed}: {steps_without}"
            );
            assert_eq!(world.disks[1].get("a").unwrap().bytes, Some(b"new".into()));
        }
    }

    /// Then it is an edit for the others, so they have the old version until the new one is there, and
    /// if one of them renamed the file meanwhile, it is still one file.
    #[test]
    #[ignore = "needs a decision: the device would give the new file the id of the old one"]
    fn what_replaces_a_file_keeps_its_id() {
        for (is_renamed, seed) in [false, true]
            .into_iter()
            .flat_map(|is_renamed| (0..8).map(move |seed| (is_renamed, seed)))
        {
            let mut world = World::new(Engine::default(), 2, Rand64::new(seed));
            change(&mut world, |disk, _| put(disk, 1, "a", Some("old")));
            world.settle().unwrap();
            change(&mut world, |disk, rng| {
                disk.remove("a");
                disk.create("a".into(), Some(b"new".into()), rng);
            });
            let name = if is_renamed { "b" } else { "a" };
            world.disks[1].relocate("a", name);
            world.catch_up(0).unwrap();
            world.devices[1].scan(&world.disks[1]).unwrap();
            world.pull(1, None).unwrap();
            while world.sync_one(1).unwrap() {
                assert!(world.disks[1].get(name).is_some(), "seed {seed}");
            }
            world.catch_up(0).unwrap();
            for disk in &world.disks {
                let expected = Entry {
                    id: FileId(1),
                    bytes: Some(b"new".into()),
                };
                assert!(disk.iter().eq([(name, &expected)]), "seed {seed}");
            }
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

    /// Every user moves a deep folder into that of the next one, all at the same time. Only the move of
    /// the one who syncs last closes the circle and is undone, also if that device is killed meanwhile.
    #[test]
    fn a_circle_of_many_users_is_open_at_the_last_move() {
        let users = (3..6).flat_map(|devices| (0..devices).map(move |last| (devices, last)));
        for ((devices, last), steps) in users.flat_map(|it| (0..5).map(move |steps| (it, steps))) {
            let mut world = World::new(Engine::default(), devices, Rand64::new(steps));
            change(&mut world, |disk, rng| {
                for user in 0..devices {
                    for folder in ["", "/d", "/d/d"] {
                        disk.create(format!("{user}{folder}"), None, rng);
                    }
                    let bytes = Some(user.to_string().into());
                    disk.create(format!("{user}/d/d/x"), bytes, rng);
                }
            });
            world.settle().unwrap();
            for (user, disk) in world.disks.iter_mut().enumerate() {
                let next = (user + 1) % devices;
                disk.relocate(&user.to_string(), &format!("{next}/d/d/{user}"));
            }
            world.users.contradicted = true;
            for user in last + 1..last + devices {
                world.catch_up(user % devices).unwrap();
            }
            world.pull(last, None).unwrap();
            for step in 0..steps {
                let fault = (step + 1 == steps).then_some(Fault::Killed);
                let World {
                    rng,
                    server,
                    devices,
                    disks,
                    kept,
                    ..
                } = &mut world;
                let device = &mut devices[last];
                device
                    .sync_one(&mut disks[last], server, kept, rng, fault)
                    .unwrap();
            }
            world.devices[last].restart(&mut world.disks[last]).unwrap();
            assert_eq!(world.settle(), Ok(()));
            let chain = (1..=devices).map(|n| ((last + n) % devices).to_string());
            let chain: Vec<_> = chain.rev().collect();
            let path = chain.join("/d/d/") + "/d/d/x";
            let bytes = world.disks[0].get(&path).map(|entry| entry.bytes.clone());
            let first = (last + 1) % devices;
            assert_eq!(bytes, Some(Some(first.to_string().into())), "{path}");
            assert_eq!(world.disks[0].iter().count(), 4 * devices);
        }
    }

    /// Many programs save by replacing a file with a new one. If they do that with a file on a detour,
    /// nobody chose that name either. Some keep the old one beside it, with a longer name.
    #[test]
    fn what_replaces_a_file_on_a_detour_gets_its_name_back() {
        // Whether the device uploads or downloads first depends on the seed.
        for (case, seed) in (0..6).flat_map(|case| (0..8).map(move |seed| (case, seed))) {
            let steps = 1 + case % 2;
            let backup = [None, Some("~"), Some(".bak")][case / 2];
            let mut world = world_with_swapped_files(seed);
            world.catch_up(0).unwrap();
            world.pull(1, None).unwrap();
            for _ in 0..steps {
                world.sync_one(1).unwrap();
            }
            let detour = format!("{DETOUR}{:032x}", 1);
            let old = world.disks[1].items();
            match backup {
                Some(end) => world.disks[1].relocate(&detour, &format!("{detour}{end}")),
                None => assert!(world.disks[1].remove(&detour).is_some()),
            }
            let bytes = Some(b"saved".to_vec());
            world.disks[1].create(detour, bytes, &mut world.rng);
            world.users.record(&old, &world.disks[1].items());
            world.users.contradicted = true;
            assert_eq!(
                world.settle(),
                Ok(()),
                "{steps} steps, {backup:?}, seed {seed}"
            );
        }
    }

    /// The first user replaces the file with the rules, or swaps its name with that of another one. The
    /// other device took the old rules away and the new ones do not fit on its disk yet, or it was
    /// stopped there. Both forbid to send the new file, and nobody can take it back.
    #[test]
    fn a_new_file_is_not_sent_while_the_rules_are_away() {
        let swap: fn(&mut Disk, &mut Rand64) = |disk, _| disk.swap(".gitignore", "old");
        let replace: fn(&mut Disk, &mut Rand64) = |disk, rng| {
            disk.remove(".gitignore");
            disk.create(".gitignore".into(), Some(b"secret\n#new\n".into()), rng);
        };
        let hasty = Engine {
            waits_for_rules: |_, _, _, _, _| false,
            ..Engine::default()
        };
        let has = |world: &World, name: &str| world.server.paths().contains_key(name);
        let engines = [(Engine::default(), false), (hasty, true)];
        let cases = [swap, replace].into_iter();
        let cases = cases.flat_map(|replace_rules| engines.map(|engine| (replace_rules, engine)));
        for (replace_rules, (engine, sends)) in cases {
            let mut is_sent = false;
            // Whether the device uploads or downloads first depends on the seed.
            for seed in 0..8 {
                let mut world = World::new(engine, 2, Rand64::new(seed));
                change(&mut world, |disk, _| {
                    for (id, path, bytes) in
                        [(1, ".gitignore", "secret\n"), (2, "old", "secret\n#\n")]
                    {
                        put(disk, id, path, Some(bytes));
                    }
                });
                world.settle().unwrap();
                change(&mut world, replace_rules);
                world.catch_up(0).unwrap();
                world.pull(1, None).unwrap();
                world.devices[1].is_full = true;
                while world.disks[1].get(".gitignore").is_some() {
                    assert_eq!(world.sync_one(1), Ok(true));
                }
                put(&mut world.disks[1], 3, "secret", Some("password"));
                put(&mut world.disks[1], 4, "public", Some("hello"));
                world.devices[1].scan(&world.disks[1]).unwrap();
                while world.sync_one(1).unwrap() {}
                is_sent |= has(&world, "secret");
                world.users.contradicted = true;
                world.settle().unwrap();
                assert!(has(&world, "public"));
            }
            assert_eq!(is_sent, sends);
        }
    }

    /// The first user renames a folder in which the second one has just made another one. That one
    /// waits for the renaming, and the file in it cannot be sent before. Both must follow at once and
    /// not with the next sync, which can be much later.
    #[test]
    fn what_relies_on_something_that_waits_is_sent_right_after_it() {
        // What the device does first, and what comes between the two, depends on the seed.
        for seed in 0..16 {
            let mut world = World::new(Engine::default(), 2, Rand64::new(seed));
            change(&mut world, |disk, _| put(disk, 1, "old", None));
            world.settle().unwrap();
            change(&mut world, |disk, _| disk.relocate("old", "new"));
            world.catch_up(0).unwrap();
            put(&mut world.disks[1], 2, "old/folder", None);
            put(&mut world.disks[1], 3, "other", Some("other"));
            put(&mut world.disks[1], 4, "old/folder/file", Some("file"));
            world.catch_up(1).unwrap();
            let paths = world.server.paths();
            let expected = ["new", "new/folder", "new/folder/file", "other"];
            assert!(paths.keys().eq(expected), "seed {seed}: {paths:?}");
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
                    world.devices[0].restart(&mut world.disks[0]).unwrap();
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
            devices[1].restart(&mut disks[1]).unwrap();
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

    /// How long this thread has been running. Unlike a clock, it does not count what other programs do.
    fn cpu_time() -> Duration {
        clock_gettime(ClockId::ThreadCPUTime).try_into().unwrap()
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
            let start = cpu_time();
            assert!(world.catch_up(device).unwrap() > FILES);
            let elapsed = cpu_time() - start;
            assert!(elapsed < Duration::from_secs(10), "took {elapsed:?}");
        }
        world.settle().unwrap();
        assert_eq!(world.kept.len(), FILES);
    }
}
