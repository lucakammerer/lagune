//! Syncs a folder with the server.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque},
    fs::{self, File},
    io::{self, ErrorKind, Read, Seek, SeekFrom},
    iter, mem,
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
    vec,
};

use blake3::{Hash, Hasher};
use engine::{
    Aside, Content, FileId, Held, Kind, Node, Op, RULE_FILES, Repositories, Synced, Tree,
};
use protocol::{Batch, Cursor, Refusal};
use rustix::time::{ClockId, clock_gettime};

use crate::{
    Error, Folder, Plan, Remote,
    state::{Loaded, State},
};

/// The least time from one sync to the next. What a program saves within this time is sent once, and one
/// that saves all the time does not keep the device busy.
const REST: Duration = Duration::from_millis(500);

/// How many times longer than it takes to look for changes that caused no event the device then does
/// without that, so it never needs more than a hundredth of a processor for it.
const PATIENCE: u32 = 100;

/// Called after every sync and when a pause begins, and without a result before each step of a sync.
pub type Report<'a> = dyn FnMut(&Device, Option<&Result<(), Error>>) + 'a;

/// How often a running device does what no event asks for.
pub struct Pace {
    /// Asks whether others changed something, and syncs even if they did not, because not every change
    /// in the folder causes an event. The latter less often if it takes long.
    pub scan: Duration,
    /// Reads all files again, see [`Folder::verify`].
    pub verification: Duration,
}

/// A device that keeps its folder the same as the server. If the process is killed, a new one with the
/// same state goes on where it was.
pub struct Device {
    server: Remote,
    /// What the journal calls this device.
    number: i64,
    folder: Folder,
    /// Where its user sees that folder.
    path: PathBuf,
    state: State,
    synced: Synced,
    /// The server, up to the entry `cursor` of its journal.
    remote: Tree,
    cursor: Cursor,
    /// The number of the last request.
    sent: i64,
    /// What it asked the server to do if nobody knows whether that happened.
    pending: Vec<Op>,
    /// The process before this one may have been killed before it stored what it had done.
    is_restarted: bool,
    /// Something in the folder counted as synced at the last scan, but does not any more.
    is_outdated: bool,
    /// What moved in the folder since the last scan. Other rules may match what is new in it.
    moved: BTreeSet<FileId>,
    /// What is left to get out of the way before anything is planned.
    asides: VecDeque<Aside>,
    /// What could not get out of the way. The plan does without that.
    held: Held,
    /// What is left of the plans for both sides.
    downloads: VecDeque<Op>,
    uploads: VecDeque<Op>,
    is_upload_next: bool,
    /// Something in these plans was not possible, so what relies on it is not either. It comes back
    /// with the next plan.
    left_out: bool,
    /// What of that waits for a download.
    waiting: Vec<Op>,
    /// What the user changed at the wrong moment since this sync began. The second time it has to
    /// wait for the next sync. Otherwise a file that changes all the time would hold up all others.
    interrupted: BTreeSet<FileId>,
    /// The first reason why something in the current plan was left out.
    problem: Option<Error>,
    /// The path of everything that was, and why.
    problems: BTreeMap<String, String>,
    /// When the last sync began.
    began: SystemTime,
}

impl Device {
    /// `server` and `number` are from [`crate::login`]. `state` is the file for what this device has to
    /// know after a restart, which is created if it does not exist.
    ///
    /// # Errors
    /// If the state is in the synced folder, if another process syncs with it or with this folder, or if
    /// the folder is not the one that was synced with this state before, for example because its disk is
    /// not mounted.
    pub fn open(state: &Path, folder: &Path, server: Remote, number: i64) -> io::Result<Self> {
        check_place(state, folder)?;
        let (state, mut loaded) = State::open(state)?;
        let opened = open_folder(folder, &mut loaded)?;
        Ok(Self::new(state, loaded, (folder, opened), server, number))
    }

    fn new(
        state: State,
        loaded: Loaded,
        (path, folder): (&Path, Folder),
        server: Remote,
        number: i64,
    ) -> Self {
        Self {
            server,
            number,
            folder,
            path: path.into(),
            state,
            synced: loaded.synced,
            remote: loaded.remote,
            cursor: loaded.cursor,
            sent: loaded.sent,
            pending: loaded.pending,
            is_restarted: true,
            is_outdated: false,
            moved: BTreeSet::new(),
            asides: VecDeque::new(),
            held: Held::default(),
            downloads: VecDeque::new(),
            uploads: VecDeque::new(),
            is_upload_next: true,
            left_out: false,
            waiting: Vec::new(),
            interrupted: BTreeSet::new(),
            problem: None,
            problems: BTreeMap::new(),
            began: SystemTime::now(),
        }
    }

    /// What the next sync would do if nothing else happened before it. The arguments are those of
    /// [`Device::open`]. Changes nothing, neither here nor on the server. Another process can sync
    /// meanwhile, but has to wait for a moment in the end.
    ///
    /// # Errors
    /// As for [`Device::open`] and [`Device::sync`]. If only the server is out of reach, there is a
    /// plan nevertheless.
    pub fn plan_only(
        state: &Path,
        path: &Path,
        mut server: Remote,
        number: i64,
    ) -> Result<Plan, Error> {
        check_place(state, path).map_err(Error::Disk)?;
        let open = |mut loaded: Loaded| {
            let (mark, known) = (loaded.mark.take(), mem::take(&mut loaded.keys));
            let folder = Folder::open_to_look(path, mark, known)?;
            io::Result::Ok((loaded, folder))
        };
        let look = || {
            let (state, loaded) = State::look(state)?;
            let (loaded, folder) = open(loaded)?;
            io::Result::Ok((state, loaded, folder))
        };
        // Reading all files can take hours, and nobody has to wait for that.
        let (held, loaded, mut folder) = look().map_err(Error::Disk)?;
        drop(held);
        folder.only_look(BTreeMap::new());
        let scanned = folder.scan(&loaded.synced, &loaded.remote, &mut |_| new_id());
        scanned.map_err(Error::Disk)?;
        let (mut contents, mut cursor) = (folder.contents(), loaded.cursor);
        let mut is_restored = false;
        let (entries, away) = loop {
            match server.look(cursor) {
                Ok(entries) => break (entries, None),
                Err(Error::Refused(Refusal::Ahead)) if !is_restored => {
                    (cursor, is_restored) = (Cursor::START, true);
                }
                Err(error @ Error::Failed(_)) => break (Vec::new(), Some(error)),
                Err(error) => return Err(error),
            }
        };

        // What is in the folder now fits to what is stored as after a kill. It would not if the other
        // process went on.
        let (mut state, mut loaded, mut folder) = look().map_err(Error::Disk)?;
        let mut looks = 1;
        let mut device = loop {
            folder.only_look(contents);
            let mut device = Self::new(state, loaded, (path, folder), server, number);
            device.scan()?;
            let found = device.folder.local().clone();
            device.recognise_changes()?;
            if *device.folder.local() == found || looks == 3 {
                break device;
            }
            // The other process may have finished between these two scans what it had begun. The first
            // one has forgotten what was prepared for that, so to the second one it looks like a change
            // by the user. It is stored, and there is no second operation that could come in between.
            looks += 1;
            contents = device.folder.contents();
            (state, server) = (device.state, device.server);
            (loaded, folder) = state.loaded().and_then(open).map_err(Error::Disk)?;
        };
        if is_restored && away.is_none() {
            device.compare(entries)?;
        } else {
            let known = usize::try_from(device.cursor.seen - cursor.seen).unwrap_or_default();
            let entries: Vec<_> = entries.into_iter().skip(known).collect();
            device.check_knows_itself(&entries)?;
            device.receive(entries)?;
        }
        let local = device.pretend_asides()?;
        let (target, remote_target, unsure) = device.outcome();
        Ok(Plan::new(
            away,
            (&device.remote, &remote_target),
            (&local, &target),
            &unsure,
        ))
    }

    /// The folder and the server after everything in the plans that is possible, as far as anybody can say
    /// before. Rules that arrive with it may still forbid to send the last ones.
    fn outcome(&mut self) -> (Tree, Tree, BTreeSet<FileId>) {
        let new = self.uploads.iter().filter(|op| self.waits_for_rules(op));
        let unsure = new.map(Op::id).collect();
        let mut local = self.folder.local().clone();
        for op in &self.downloads {
            // What relies on something that was left out fails too.
            if self.held.allows_local(op)
                && self.repository(op).is_none()
                && self.folder.in_the_way(op).is_none()
                && local.apply(op).is_ok()
            {
                self.synced.apply(op);
            }
        }
        let mut remote = self.remote.clone();
        let mut left_out = false;
        let uploads = self.uploads.make_contiguous();
        let mut rest = &*uploads;
        while !rest.is_empty() {
            let (ops, others) = rest.split_at(engine::batch_len(&remote, rest));
            rest = others;
            let waits = |op: &Op| {
                let synced = &self.synced;
                synced.waits_for_rules(op, &self.remote, &local, &self.held)
            };
            if ops
                .iter()
                .any(|op| !self.held.allows_remote(op) || waits(op))
                || left_out && !is_possible(&remote, ops)
            {
                left_out = true;
                continue;
            }
            for op in ops {
                remote.apply(op).expect("a plan is possible");
            }
        }
        (local, remote, unsure)
    }

    /// Plans as if everything had got out of the way that has to. Returns the folder as it is.
    fn pretend_asides(&mut self) -> Result<Tree, Error> {
        let mut local = None;
        loop {
            self.plan()?;
            let asides = mem::take(&mut self.asides);
            // This changes only what is known about the folder, and scans it again. Or it is not possible.
            let is_no_change =
                |aside: &&Aside| aside.gives_new_id() || self.repository(&aside.op).is_some();
            if let Some(aside) = asides.iter().find(is_no_change) {
                if !self.set_aside(aside)? {
                    self.held.insert(aside);
                }
                local = None;
                continue;
            }
            let local = local.get_or_insert_with(|| self.folder.local().clone());
            if asides.is_empty() {
                return Ok(mem::take(local));
            }
            for aside in &asides {
                self.folder.pretend(&aside.op).map_err(|error| {
                    let message = format!("not possible: {aside:?}, {error:?}");
                    Error::Disk(io::Error::other(message))
                })?;
                self.synced.made_room(&aside.op);
            }
        }
    }

    /// Scans the folder, asks the server for changes and does everything that is to be done on either
    /// side.
    ///
    /// # Errors
    /// If something was not possible. Unless the server or the whole folder is out of reach, everything
    /// else is synced nevertheless. The next call tries again.
    pub fn sync(&mut self) -> Result<(), Error> {
        self.sync_and_report(&mut |_| {})
    }

    fn sync_and_report(&mut self, report: &mut dyn FnMut(&Self)) -> Result<(), Error> {
        let result = self.do_steps(report);
        // Also after a pause began or the server got lost. It can take days until the next request, and
        // by then the user may have changed what was done last.
        result.and(self.commit())
    }

    fn do_steps(&mut self, report: &mut dyn FnMut(&Self)) -> Result<(), Error> {
        self.began = SystemTime::now();
        self.interrupted.clear();
        self.scan()?;
        // After the scan, because that takes the events. Otherwise there would be no rest.
        self.folder.check_is_at(&self.path).map_err(Error::Disk)?;
        if self.is_restarted {
            self.recognise_changes()?;
            self.is_restarted = false;
        }
        self.send(&Vec::new())?;
        loop {
            if self.changes_left() == 0 {
                self.forget_plans();
                self.plan()?;
            }
            report(self);
            if !self.step()? {
                break;
            }
        }
        // Each step has changed one of the trees, but in the end they are the same almost everywhere.
        self.synced.share(&self.remote);
        self.folder.share(&self.remote);
        self.problem.take().map_or(Ok(()), Err)
    }

    /// The last change of the folder by the process before this one may not be in `synced`. The engine
    /// notices that both sides are alike, but only until the user changes that file, so it has to look
    /// at once. The first scan did not know that yet.
    fn recognise_changes(&mut self) -> Result<(), Error> {
        let before = self.synced.clone();
        self.synced.restarted(&self.remote, self.folder.local());
        self.note_changes(&before);
        self.plan()?;
        self.scan()
    }

    /// When the last sync began. Nothing is known about what changed in the folder after that.
    pub fn began(&self) -> SystemTime {
        self.began
    }

    /// How much of the current plan is still to be done, on both sides.
    pub fn changes_left(&self) -> usize {
        self.asides.len() + self.downloads.len() + self.uploads.len()
    }

    /// The path of everything that the last sync had to leave out, and why.
    pub fn problems(&self) -> &BTreeMap<String, String> {
        &self.problems
    }

    pub fn folder(&self) -> &Folder {
        &self.folder
    }

    /// Syncs after every change in the folder, and as often as `pace` says. An error is no reason to
    /// stop, unless the server denies access: then it returns that.
    pub fn keep_synced(&mut self, pace: &Pace, report: &mut Report) -> Error {
        // The first scan after a start reads everything anyway.
        let mut verified = Instant::now();
        // Whether nothing asked for the next sync, and what the last one like that took.
        let (mut is_routine, mut effort) = (false, Duration::ZERO);
        loop {
            let paused = self.server.check_pause();
            if paused.is_err() {
                report(self, Some(&paused));
                while self.server.check_pause().is_err() {
                    thread::sleep(REST);
                }
            }
            let start = cpu_time();
            let mut reports = 0;
            let result = self.sync_and_report(&mut |device| {
                reports += 1;
                report(device, None);
            });
            report(self, Some(&result));
            // Every step comes with one more report. What was found then says nothing about the next one.
            if mem::take(&mut is_routine) && reports < 2 {
                effort = cpu_time() - start;
            }
            let is_away = match result {
                Err(error @ Error::Refused(Refusal::Denied)) => return error,
                Err(Error::Paused) => continue,
                result => matches!(result, Err(Error::Failed(_))),
            };
            thread::sleep(REST);
            is_routine = self.rest(pace.scan, effort * PATIENCE, is_away);
            if verified.elapsed() >= pace.verification {
                self.folder.verify();
                verified = Instant::now();
                is_routine = false;
            }
        }
    }

    /// Returns when something has happened in the folder or on the server, or if it was away, when it
    /// is back. In any case after `longest`, but not before `interval`. True if it was only that.
    fn rest(&self, interval: Duration, longest: Duration, is_away: bool) -> bool {
        let start = Instant::now();
        loop {
            if self.folder.wait(interval) {
                return false;
            }
            if start.elapsed() >= longest {
                return true;
            }
            match self.server.look(self.cursor) {
                Ok(entries) if entries.is_empty() && !is_away => {}
                Err(Error::Failed(_)) if is_away => {}
                // The next sync finds out what it is.
                _ => return false,
            }
        }
    }

    fn scan(&mut self) -> Result<(), Error> {
        self.forget_plans();
        self.is_outdated = false;
        self.moved.clear();
        let scanned = self
            .folder
            .scan(&self.synced, &self.remote, &mut |_| new_id());
        scanned.map_err(Error::Disk)
    }

    fn forget_plans(&mut self) {
        self.asides.clear();
        self.held = Held::default();
        self.downloads.clear();
        self.uploads.clear();
        self.problem = None;
        self.problems.clear();
    }

    fn commit(&mut self) -> Result<(), Error> {
        self.folder.secure().map_err(Error::Disk)?;
        self.state.set_keys(self.folder.take_changes());
        self.state.commit().map_err(Error::Disk)
    }

    fn note_changes(&mut self, before: &Synced) {
        for id in self.synced.changes_since(before) {
            self.state.set_synced(id, &self.synced);
        }
    }

    /// Whatever is done next first stores what has to be known after this.
    fn plan(&mut self) -> Result<(), Error> {
        let before = self.synced.clone();
        let planned = self.make_plans();
        self.note_changes(&before);
        planned?;
        if let Some(mark) = self.folder.mark().map_err(Error::Disk)? {
            self.state.set_mark(&mark);
        }
        Ok(())
    }

    fn make_plans(&mut self) -> Result<(), Error> {
        if self.is_outdated || !self.ignored_on_server().is_empty() {
            // It was sent before there was a rule, but the answer came after the scan. Or others
            // brought back what its user had moved to where it is ignored.
            self.scan()?;
            for id in self.ignored_on_server() {
                self.give_new_id(id);
            }
            self.scan()?;
        }
        self.left_out = false;
        self.waiting.clear();
        let before = self.synced.clone();
        let (local, ignored) = self.folder.without_closed(&self.remote);
        let (local, ignored) = (&*local, &*ignored);
        match engine::merge(&mut self.synced, &self.remote, local, ignored, &self.held) {
            Ok(merged) => {
                let on_disk = engine::with_ignored(&self.synced, &merged, local, ignored);
                self.downloads = engine::plan(local, &on_disk).into();
                self.uploads = engine::plan(&self.remote, &merged).into();
            }
            Err(asides) => self.asides = asides.into(),
        }
        let mut forgotten = self.synced.forgotten_since(&before, local, ignored);
        forgotten.retain(|&id| self.folder.knows(id));
        if !forgotten.is_empty() {
            // What it planned is about the old ids.
            self.synced = before;
            self.synced.note_local(&self.remote, local, ignored);
        }
        let (local, by_rules) = (self.folder.local(), self.folder.by_rules());
        self.held.repositories = if self.downloads.is_empty() && self.asides.is_empty() {
            Repositories::default()
        } else {
            Repositories::new(&self.remote, local)
        };
        if !self.asides.iter().any(Aside::gives_new_id) {
            self.synced
                .keep_ignored(&self.remote, local, by_rules, &self.held);
        }
        if !forgotten.is_empty() {
            forgotten.into_iter().for_each(|id| self.give_new_id(id));
            self.scan()?;
            return self.make_plans();
        }
        // Whatever has the id of something new is in an ignored folder.
        let ops = self.asides.iter().map(|aside| &aside.op);
        let created = ops.chain(&self.downloads).filter_map(|op| match op {
            Op::Create { id, .. } => Some(*id),
            _ => None,
        });
        let taken: Vec<_> = created.filter(|&id| self.folder.knows(id)).collect();
        taken.into_iter().for_each(|id| self.give_new_id(id));
        Ok(())
    }

    fn ignored_on_server(&self) -> Vec<FileId> {
        let ignored = self.folder.ignored().iter().copied();
        ignored
            .filter(|&id| self.remote.get(id).is_some())
            .collect()
    }

    /// Others still have `id`, or have it back, or have deleted it. What is here is something else from now
    /// on.
    fn give_new_id(&mut self, id: FileId) {
        let new = new_id();
        self.folder.change_id(id, new);
        self.synced.separate(id, new);
    }

    /// Asks the server what changed, after it did everything in `batch`. False if the server ignored
    /// that. Then the rest of the plan for it is given up too.
    fn send(&mut self, batch: &Batch) -> Result<bool, Error> {
        // After a restore from a backup, `sent` is lower than what the server has already had. It
        // ignores everything up to that.
        let now = SystemTime::now().duration_since(UNIX_EPOCH);
        let now = now.map_or(0, |time| time.as_millis() as i64);
        self.sent = now.max(self.sent + 1);
        self.state.set_sent(self.sent);
        if !batch.is_empty() {
            self.pending = batch.iter().map(|(op, _)| op.clone()).collect();
            self.state.set_pending(&self.pending);
        }
        self.commit()?;
        let answer = self.server.sync(self.sent, self.cursor, batch);
        if matches!(answer, Err(Error::Refused(Refusal::Ahead))) {
            let journal = self.server.look(Cursor::START)?;
            return self.compare(journal).map(|()| true);
        }
        let entries = answer?;
        self.check_knows_itself(&entries)?;
        // Either the batch is in the answer or what others did before it, unless the server had a later
        // request already. The next number may still be too low, for years if a clock was wrong.
        let is_ignored = entries.is_empty() && !batch.is_empty();
        self.receive(entries)?;
        if is_ignored {
            let message = "the server ignores what this device sends, because it had a later request \
                           from it. Maybe the clock was wrong, or a copy of this computer syncs too. \
                           If this goes on, the device has to log in as a new one";
            let error = Error::Disk(io::Error::other(message));
            self.problem.get_or_insert(error);
            self.uploads.clear();
        }
        Ok(!is_ignored)
    }

    /// `journal` is all that the server has. If this device has seen something else, the server was
    /// restored from a backup. Then the device goes back to the last entry that both have. What happened
    /// after that counts as done by its user, so it is sent again.
    fn compare(&mut self, mut journal: Vec<(i64, Op)>) -> Result<(), Error> {
        let checks = self.state.checks().map_err(Error::Disk)?;
        let mut common = Tree::default();
        let mut cursor = Cursor::START;
        let mut len = 0;
        for (entry, check) in journal.iter().zip(checks) {
            let next = cursor.after(entry);
            if next.check != check {
                break;
            }
            follow(&mut common, &entry.1)?;
            (cursor, len) = (next, len + 1);
        }
        let later = journal.split_off(len);
        if cursor == self.cursor {
            return self.receive(later);
        }

        self.scan()?;
        let before = self.synced.clone();
        // Of what was deleted since then, something may still be here, because its user had moved it to
        // where it is ignored. It is something else, also if it is somewhere else by now.
        let (local, ignored) = (self.folder.local(), self.folder.ignored());
        let is_another = |id| self.synced.is_another(id, &self.remote, local, ignored);
        let ids = common.iter().map(|(id, _)| id);
        let others = ids.filter(|&id| self.folder.knows(id) && is_another(id));
        let others: Vec<_> = others.collect();
        others.into_iter().for_each(|id| self.give_new_id(id));
        self.note_changes(&before);
        self.scan()?;
        let before = self.synced.clone();
        let ops = journal.iter().map(|(_, op)| op);
        let (local, ignored) = (self.folder.local(), self.folder.ignored());
        self.synced
            .rewind(&self.remote, local, ignored, &common, ops);
        self.note_changes(&before);

        let lost = mem::replace(&mut self.remote, common);
        for (id, _) in lost.iter().chain(self.remote.iter()) {
            self.state.set_remote(id, &self.remote);
        }
        self.state.rewind(self.cursor, cursor);
        self.cursor = cursor;
        // What was sent without an answer came after something that this server does not have, so it is not
        // in `later` either. What looks like it is an older change by this device.
        self.take_pending();
        self.receive(later)?;
        self.scan()
    }

    /// Fails if everything that this device had stored is gone. `entries` are those of the journal after
    /// `cursor`. After [`Device::compare`] that proves nothing: a backup can be from before the first
    /// one that the device has seen.
    fn check_knows_itself(&self, entries: &[(i64, Op)]) -> Result<(), Error> {
        let mut own = entries.iter().filter(|(device, _)| *device == self.number);
        if self.cursor.seen > 0 || !self.pending.is_empty() || own.next().is_none() {
            return Ok(());
        }
        // All that is left in the folder would look new, and be there twice.
        let message = "the server knows this device, but what the device had stored is gone. It has to \
                       log in as a new one";
        Err(Error::Disk(io::Error::new(ErrorKind::InvalidData, message)))
    }

    /// What this device asked the server to do before the answer that has just come. What that deletes is
    /// something new if its user brings it back, see [`Synced::forgotten_since`]. Also if the server has not
    /// done it: others may have heard of it before a restore.
    fn take_pending(&mut self) -> Vec<Op> {
        let pending = mem::take(&mut self.pending);
        if !pending.is_empty() {
            self.state.set_pending(&self.pending);
        }
        if pending.iter().any(|op| matches!(op, Op::Delete { .. })) {
            let before = self.synced.clone();
            for op in &pending {
                if let Op::Delete { id } = op {
                    self.is_outdated |= self.folder.local().get(*id).is_some();
                    self.give_new_id(*id);
                }
            }
            self.note_changes(&before);
        }
        pending
    }

    /// `entries` are those of the journal after `cursor`.
    fn receive(&mut self, entries: Vec<(i64, Op)>) -> Result<(), Error> {
        let mut pending = self.take_pending().into_iter();
        let mut created = Vec::new();
        for entry in entries {
            let cursor = self.cursor.after(&entry);
            let (device, op) = entry;
            follow(&mut self.remote, &op)?;
            self.cursor = cursor;
            self.state.set_remote(op.id(), &self.remote);
            self.state.set_cursor(self.cursor);
            // If it did not ask for that, its state is older, for example because the whole disk was
            // restored from a backup. Then the folder never had it, as if another device had done it.
            if device == self.number && pending.next().as_ref() == Some(&op) {
                // Not known yet if the answer to the upload got lost. The folder has or had it, so
                // from here on only what the user does later counts as a change.
                self.synced.apply(&op);
                self.state.set_synced(op.id(), &self.synced);
                // The scan has to know that too. Otherwise what is mounted over it, for example, would
                // count as something new, and this as deleted.
                let is_here = self.folder.local().get(op.id()).is_some();
                self.is_outdated |= is_here == matches!(op, Op::Delete { .. });
                if self.uploads.front() == Some(&op) {
                    self.uploads.pop_front();
                    continue;
                }
            } else if matches!(op, Op::Create { .. }) {
                created.push(op.id());
            }
            self.forget_plans();
        }
        let (local, ignored) = (self.folder.local(), self.folder.ignored());
        created.retain(|&id| {
            // Together with the entry, because after a kill nothing else knows that it came back.
            self.folder.knows(id) && self.synced.is_another(id, &self.remote, local, ignored)
        });
        if !created.is_empty() {
            let before = self.synced.clone();
            created.into_iter().for_each(|id| self.give_new_id(id));
            self.note_changes(&before);
            self.is_outdated = true;
        }
        Ok(())
    }

    /// Does the next step, on either side. False if there is none that is possible now.
    fn step(&mut self) -> Result<bool, Error> {
        while self.changes_left() > 0 {
            // Again after everything that was not possible, because that can take long too.
            self.server.check_pause()?;
            if let Some(aside) = self.asides.pop_front() {
                if self.set_aside(&aside)? {
                    return Ok(true);
                }
                self.held.insert(&aside);
                if self.asides.is_empty() {
                    self.plan()?;
                }
                continue;
            }
            // Neither side waits for the other.
            self.is_upload_next = !self.is_upload_next;
            let is_upload =
                self.downloads.is_empty() || self.is_upload_next && !self.uploads.is_empty();
            if is_upload && self.upload()? || !is_upload && self.download()? {
                return Ok(true);
            }
            self.left_out = true;
        }
        // If a download ended a wait, a new plan has more to send: also what relied on that.
        Ok(self.waiting.iter().any(|op| !self.waits_for_rules(op)))
    }

    /// The user changed `id` after the scan, or is still doing so. False if it is not the first time.
    fn scan_again(&mut self, id: FileId) -> Result<bool, Error> {
        if self.interrupted.insert(id) {
            return self.scan().map(|()| true);
        }
        let error = io::Error::new(ErrorKind::ResourceBusy, "it changes all the time");
        Ok(self.leave_out(id, Error::Disk(error)))
    }

    /// Something about `id` is not possible now. Others may still be. Always false.
    fn leave_out(&mut self, id: FileId, mut reason: Error) -> bool {
        self.problems.insert(self.path(id), reason.to_string());
        if let Error::Disk(error) = &mut reason {
            let node = self.folder.local().get(id).or(self.remote.get(id));
            let name = node.map_or(".", |node| &node.name);
            *error = io::Error::new(error.kind(), format!("{name:?}: {error}"));
        }
        self.problem.get_or_insert(reason);
        false
    }

    /// The repository that `op` would change or make in the folder, see [`Repositories`].
    fn repository(&self, op: &Op) -> Option<FileId> {
        let (remote, local) = (&self.remote, self.folder.local());
        self.held.repositories.changed_by(op, remote, local)
    }

    /// Always false. One reason for each of them is enough, and it matters most if something may be only
    /// here, because nothing sends that later.
    fn leave_repository(&mut self, repository: FileId, is_only_here: bool) -> bool {
        if !is_only_here && self.problems.contains_key(&self.path(repository)) {
            return false;
        }
        let reason = if is_only_here {
            "it is a repository for Git, so what others do in it does not come here. Something in \
             it may be only here now, because others have deleted it or have something else in \
             its place. A copy of the whole folder with another name would be sent"
        } else {
            "it is a repository for Git, or would be with what others put there, and Git runs \
             what a repository says. So that does not come here"
        };
        let error = io::Error::new(ErrorKind::PermissionDenied, reason);
        self.leave_out(repository, Error::Disk(error))
    }

    /// Whether the server has something else in the place of `id`, which others deleted. Git saves nearly
    /// every file as a new one.
    fn is_replaced(&self, id: FileId) -> bool {
        let local = self.folder.local();
        let mut names = Vec::new();
        let mut above = id;
        while self.remote.get(above).is_none()
            && let Some(node) = local.get(above)
        {
            names.push(&node.name);
            above = node.parent;
        }
        let mut names = names.into_iter().rev();
        let found = names.try_fold(above, |folder, name| self.remote.at(folder, name));
        found.is_some()
    }

    /// `op` is not possible now, because something else is not.
    fn let_wait(&mut self, op: &Op) {
        let reason = "it waits for something else that is not possible now";
        let path = self.path(op.id());
        self.problems.entry(path).or_insert(reason.into());
    }

    fn path(&self, id: FileId) -> String {
        let local = self.folder.local();
        let tree = match local.get(id) {
            Some(_) => local,
            None => &self.remote,
        };
        match id {
            FileId::ROOT => ".".into(),
            _ => tree.names(id).join("/"),
        }
    }

    /// Copies or renames something in the folder only, as if the user had done it. False if that is not
    /// possible now.
    fn set_aside(&mut self, aside: &Aside) -> Result<bool, Error> {
        let Aside { id, op } = aside;
        if aside.gives_new_id() {
            let is_current = self.folder.is_current(*id).map_err(Error::Disk)?;
            if !is_current {
                return self.scan_again(*id);
            }
            let before = self.synced.clone();
            self.folder.change_id(*id, op.id());
            self.synced.change_id(*id, op.id());
            self.synced.apply(op);
            self.note_changes(&before);
            self.scan()?;
            return Ok(true);
        }
        if let Some(repository) = self.repository(op) {
            let is_ignored = self.folder.ignored().contains(id);
            return Ok(self.leave_repository(repository, !is_ignored));
        }
        let is_copy = matches!(op, Op::Create { .. });
        let has_rules = |this: &Self| this.folder.local().get(*id).is_some_and(has_rules);
        let had_rules = has_rules(self);
        let mut set_aside = || {
            if !is_copy {
                return apply(
                    &mut self.folder,
                    &mut self.state,
                    op,
                    &mut io::empty(),
                    true,
                );
            }
            self.folder.secure()?;
            let state = &mut self.state;
            let copy = self.folder.copy_after(*id, op, &mut |changes| {
                state.set_keys(changes);
                state.commit()
            });
            match copy {
                // Changed while it was copied.
                Err(error) if error.kind() == ErrorKind::InvalidData => Ok(false),
                result => result,
            }
        };
        match set_aside() {
            Ok(true) => {
                if !is_copy {
                    self.moved.insert(*id);
                    self.synced.made_room(op);
                    self.state.set_synced(*id, &self.synced);
                    // What the last scan says about the rules would count as said without this file.
                    self.is_outdated |= had_rules || has_rules(self);
                }
                Ok(true)
            }
            Ok(false) => self.scan_again(*id),
            Err(error) => Ok(self.leave_out(*id, Error::Disk(error))),
        }
    }

    fn waits_for_rules(&self, op: &Op) -> bool {
        let (remote, local) = (&self.remote, self.folder.local());
        self.synced.waits_for_rules(op, remote, local, &self.held)
    }

    /// Sends the next operation, or all that belong together at once. False if that is left out, for
    /// example until this device has the rules for it.
    fn upload(&mut self) -> Result<bool, Error> {
        let len = engine::batch_len(&self.remote, &self.uploads);
        let ops: Vec<_> = self.uploads.iter().take(len).cloned().collect();
        let waiting = ops.iter().filter(|op| self.waits_for_rules(op));
        let waiting: Vec<_> = waiting.cloned().collect();
        let is_allowed = waiting.is_empty() && ops.iter().all(|op| self.held.allows_remote(op));
        let local = self.folder.local();
        let is_new = |op: &Op| matches!(op, Op::Create { .. });
        let has_moved = |op: &Op| {
            let above = |id: &FileId| Some(local.get(*id)?.parent);
            let mut folders = iter::successors(local.get(op.id()).map(|node| node.parent), above);
            is_new(op) && folders.any(|id| self.moved.contains(&id))
        };
        let is_sent = if !is_allowed || self.left_out && !is_possible(&self.remote, &ops) {
            ops.iter().for_each(|op| self.let_wait(op));
            self.waiting.extend(waiting);
            false
        } else if ops.iter().any(has_moved)
            || ops.iter().any(is_new) && self.folder.has_new_rules().map_err(Error::Disk)?
        {
            // The rules may forbid it by now, and nobody can take back what is sent.
            return self.scan().map(|()| true);
        } else {
            self.send_ops(ops)?
        };
        if !is_sent {
            self.uploads.drain(..len.min(self.uploads.len()));
        }
        Ok(is_sent)
    }

    fn send_ops(&mut self, ops: Vec<Op>) -> Result<bool, Error> {
        let mut batch = Batch::new();
        let mut files = Vec::new();
        let mut lens = HashMap::new();
        for op in ops {
            let mut hashes = Vec::new();
            if let Some(content) = op.content() {
                let id = op.id();
                let mut read = || {
                    let Some(file) = self.folder.read(id)? else {
                        return Ok(None);
                    };
                    Ok(cut(&file, content)?.map(|chunks| (file, chunks)))
                };
                match read() {
                    Ok(Some((file, chunks))) => {
                        files.push((id, file));
                        hashes = chunks.iter().map(|(hash, _)| *hash).collect();
                        lens.extend(chunks);
                    }
                    Ok(None) => return self.scan_again(id),
                    Err(error) => return Ok(self.leave_out(id, Error::Disk(error))),
                }
            }
            batch.push((op, hashes));
        }
        let first = batch.first().map(|(op, _)| op.id());
        let mut missing: HashSet<_> = match (self.send(&batch), first) {
            (Err(Error::Refused(Refusal::Missing(missing))), _) => missing.into_iter().collect(),
            // The others may be smaller, or make space.
            (Err(error @ Error::Refused(Refusal::Full)), Some(id)) => {
                return Ok(self.leave_out(id, error));
            }
            (result, _) => return result,
        };
        // One alone is refused before anything of it is stored.
        if missing.len() > 1
            && let Some((id, _)) = files.first()
        {
            let len = missing.iter().filter_map(|hash| lens.get(hash)).sum();
            // Whatever else went wrong, the next question shows it, or the server is an older one.
            if let Err(error @ Error::Refused(Refusal::Full)) = self.server.room(len) {
                return Ok(self.leave_out(*id, error));
            }
        }
        for (id, file) in &mut files {
            let result = file.rewind().map_err(Error::Disk);
            // A file can have the same one many times.
            let result = result.and_then(|()| put(&self.server, file, |hash| missing.remove(hash)));
            match result {
                Err(error @ (Error::Disk(_) | Error::Refused(Refusal::Full))) => {
                    return Ok(self.leave_out(*id, error));
                }
                result => result?,
            }
        }
        // That can take hours, and only what comes now makes it visible for the others.
        let is_new = |(op, _): &(Op, _)| matches!(op, Op::Create { .. });
        if batch.iter().any(is_new) && self.folder.has_new_rules().map_err(Error::Disk)? {
            return self.scan().map(|()| true);
        }
        match (self.send(&batch), files.first()) {
            // Changed after it was cut.
            (Err(Error::Refused(Refusal::Missing(_))), Some((id, _))) => self.scan_again(*id),
            (Err(error @ Error::Refused(Refusal::Full)), Some((id, _))) => {
                Ok(self.leave_out(*id, error))
            }
            (result, _) => result,
        }
    }

    /// Does the next operation in the folder. False if that is left out.
    fn download(&mut self) -> Result<bool, Error> {
        let Some(op) = self.downloads.pop_front() else {
            return Ok(false);
        };
        let id = op.id();
        if let Some(repository) = self.repository(&op) {
            let is_only_here = matches!(op, Op::Delete { .. }) && !self.is_replaced(id);
            return Ok(self.leave_repository(repository, is_only_here));
        }
        // Something further back may make room.
        if !self.held.allows_local(&op) || self.left_out && self.folder.local().check(&op).is_err()
        {
            self.let_wait(&op);
            return Ok(false);
        }
        if let Some((name, reason)) = self.folder.in_the_way(&op) {
            let message = format!("{name:?} is not synced here and has its place: {reason}");
            let error = io::Error::new(ErrorKind::AlreadyExists, message);
            return Ok(self.leave_out(id, Error::Disk(error)));
        }
        let has_rules = |this: &Self| this.folder.local().get(id).is_some_and(has_rules);
        let had_rules = has_rules(self);
        let mut chunks = Chunks::default();
        if let Some(content) = op.content() {
            match self.server.chunks(content) {
                Ok(Some(hashes)) => chunks.hashes = hashes.into_iter(),
                Ok(None) => {
                    let message = format!("the server does not have the content of {op:?}");
                    return Ok(self.leave_out(id, io::Error::other(message).into()));
                }
                Err(error) => {
                    // It is still to be done.
                    self.downloads.push_front(op);
                    return Err(error);
                }
            }
        }
        // If it has only one chunk, that is nearly always new.
        if chunks.hashes.len() > 1
            && let Op::Edit { .. } = op
            && let Ok(Some(file)) = self.folder.read(id)
            && let Ok(places) = places(&file)
        {
            chunks.old = Some((file, places));
        }
        let mut read = Download {
            server: &self.server,
            chunks: &mut chunks,
        };
        let is_sent = !matches!(op, Op::Edit { .. }) || self.is_sent(id);
        let result = apply(&mut self.folder, &mut self.state, &op, &mut read, is_sent);
        match (chunks.error, result) {
            // The server lost it, or it is damaged there. Others may still be fine.
            (Some(error @ Error::Refused(Refusal::Missing(_))), _) => Ok(self.leave_out(id, error)),
            (Some(error), _) => {
                self.downloads.push_front(op);
                Err(error)
            }
            (None, Err(error)) => Ok(self.leave_out(id, Error::Disk(error))),
            (None, Ok(false)) => self.scan_again(id),
            (None, Ok(true)) => {
                self.synced.apply(&op);
                self.state.set_synced(id, &self.synced);
                if let Op::Move { .. } = op {
                    self.moved.insert(id);
                    // The rules may say something else about what is ignored in it.
                    let is_folder = |node: &Node| node.kind == Kind::Folder;
                    self.is_outdated |= !self.folder.ignored().is_empty()
                        && self.folder.local().get(id).is_some_and(is_folder);
                }
                if had_rules || has_rules(self) {
                    self.scan()?;
                }
                Ok(true)
            }
        }
    }

    /// Whether the server has the content of `id`.
    fn is_sent(&self, id: FileId) -> bool {
        let kind = self.folder.local().get(id).map(|node| node.kind);
        let has_content = |node: &Node| Some(node.kind) == kind;
        self.synced.get(id).is_some_and(has_content)
            || self.remote.iter().any(|(_, node)| has_content(node))
    }
}

/// Otherwise the token would be sent, and every sync would change something that has to be synced.
fn check_place(state: &Path, folder: &Path) -> io::Result<()> {
    let within = fs::canonicalize(state.parent().unwrap_or(state))?;
    if within.starts_with(fs::canonicalize(folder)?) {
        let message = format!("{state:?} is in the synced folder, so it would be sent too");
        return Err(io::Error::new(ErrorKind::InvalidInput, message));
    }
    Ok(())
}

fn open_folder(path: &Path, loaded: &mut Loaded) -> io::Result<Folder> {
    match loaded.mark.take() {
        Some(mark) => Folder::open_again(path, mark, mem::take(&mut loaded.keys)),
        None => Folder::open(path),
    }
}

/// Does `op` in the folder. Everything until now is stored before that. For `is_sent` see
/// [`Folder::apply_after`].
fn apply(
    folder: &mut Folder,
    state: &mut State,
    op: &Op,
    bytes: &mut dyn Read,
    is_sent: bool,
) -> io::Result<bool> {
    folder.secure()?;
    folder.apply_after(op, bytes, is_sent, &mut |changes| {
        state.set_keys(changes);
        state.commit()
    })
}

/// Sends the chunks of a file that the server needs.
fn put(
    server: &Remote,
    file: &mut File,
    mut is_needed: impl FnMut(&Hash) -> bool,
) -> Result<(), Error> {
    for chunk in storage::chunks(file) {
        let chunk = chunk.map_err(Error::Disk)?;
        if is_needed(&blake3::hash(&chunk)) {
            server.put(&chunk)?;
        }
    }
    Ok(())
}

/// The chunks of a file and how long they are, unless it has another content by now.
fn cut(file: &File, content: Content) -> io::Result<Option<Vec<(Hash, u64)>>> {
    let mut hasher = Hasher::new();
    let mut chunks = Vec::new();
    for chunk in storage::chunks(file) {
        let chunk = chunk?;
        hasher.update(&chunk);
        chunks.push((blake3::hash(&chunk), chunk.len() as u64));
    }
    Ok((hasher.finalize() == content.0).then_some(chunks))
}

/// Where each chunk of a file begins, and how long it is.
type Places = HashMap<Hash, (u64, usize)>;

fn places(file: &File) -> io::Result<Places> {
    let mut end = 0;
    let places = storage::chunks(file).map(|chunk| {
        let chunk = chunk?;
        let place = (end, chunk.len());
        end += chunk.len() as u64;
        Ok((blake3::hash(&chunk), place))
    });
    places.collect()
}

/// What is left of a download.
#[derive(Default)]
struct Chunks {
    hashes: vec::IntoIter<Hash>,
    current: io::Cursor<Vec<u8>>,
    /// Which one `current` is.
    last: Option<Hash>,
    /// The version that is replaced, and where its chunks are. Those do not have to travel.
    old: Option<(File, Places)>,
    /// Why it stopped.
    error: Option<Error>,
}

impl Chunks {
    /// The chunk `hash` from the old version. `None` if that does not have it, or not any more.
    fn find(&self, hash: &Hash) -> Option<Vec<u8>> {
        let (file, places) = self.old.as_ref()?;
        let &(start, len) = places.get(hash)?;
        let (mut file, mut bytes) = (file, vec![0; len]);
        file.seek(SeekFrom::Start(start)).ok()?;
        file.read_exact(&mut bytes).ok()?;
        (blake3::hash(&bytes) == *hash).then_some(bytes)
    }
}

struct Download<'a> {
    server: &'a Remote,
    chunks: &'a mut Chunks,
}

impl Read for Download<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        loop {
            let len = self.chunks.current.read(buffer)?;
            if len > 0 || buffer.is_empty() {
                return Ok(len);
            }
            let bytes = match self.chunks.hashes.next() {
                Some(hash) if self.chunks.last.replace(hash) == Some(hash) => {
                    // For example the empty parts in the image of a disk.
                    self.chunks.current.set_position(0);
                    continue;
                }
                Some(hash) => {
                    let old = self.chunks.find(&hash);
                    old.map_or_else(|| self.server.get(&hash), Ok).map(Some)
                }
                // The file is about to get its place, and the last chunk may have taken long.
                None => self.server.check_pause().map(|()| None),
            };
            match bytes {
                Ok(Some(bytes)) => self.chunks.current = io::Cursor::new(bytes),
                Ok(None) => return Ok(0),
                Err(error) => {
                    self.chunks.error = Some(error);
                    return Err(io::Error::other("the download stopped"));
                }
            }
        }
    }
}

/// Does in `remote` what the server did.
fn follow(remote: &mut Tree, op: &Op) -> io::Result<()> {
    remote.apply(op).map_err(|error| {
        let message = format!("the server did what is not possible: {op:?}, {error:?}");
        io::Error::new(ErrorKind::InvalidData, message)
    })
}

/// Whether the server can do all of `ops`, one after the other.
fn is_possible(remote: &Tree, ops: &[Op]) -> bool {
    if let [op] = ops {
        return remote.check(op).is_ok();
    }
    let mut remote = remote.clone();
    ops.iter().all(|op| remote.apply(op).is_ok())
}

/// Whether `node` says what is ignored.
fn has_rules(node: &Node) -> bool {
    node.kind != Kind::Folder && RULE_FILES.contains(&&*node.name)
}

/// How long this thread has been running. Unlike a clock, it does not count what others do meanwhile.
fn cpu_time() -> Duration {
    let time = clock_gettime(ClockId::ThreadCPUTime);
    time.try_into().expect("it never runs backwards")
}

/// Nothing else ever has it.
fn new_id() -> FileId {
    let mut bytes = [0; 16];
    getrandom::fill(&mut bytes).expect("the system has random numbers");
    FileId(u128::from_ne_bytes(bytes))
}
