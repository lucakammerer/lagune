//! Syncs a folder with the server.

use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    fs::{self, File},
    io::{self, ErrorKind, Read, Seek},
    mem,
    path::Path,
    thread,
    time::{Duration, Instant, SystemTime},
    vec,
};

use blake3::{Hash, Hasher};
use engine::{Aside, Content, FileId, Held, Kind, Node, Op, RULE_FILES, Synced, Tree};
use protocol::{Batch, Cursor, Refusal};
use rustix::time::{ClockId, clock_gettime};

use crate::{
    Error, Folder, Plan, Remote,
    folder::names,
    plan::after,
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
    /// If the state is in the synced folder, if another process syncs with it, or if the folder is not
    /// the one that was synced with it before, for example because its disk is not mounted.
    pub fn open(state: &Path, folder: &Path, server: Remote, number: i64) -> io::Result<Self> {
        check_place(state, folder)?;
        let (state, mut loaded) = State::open(state)?;
        let folder = open_folder(folder, &mut loaded)?;
        Ok(Self::new(state, loaded, folder, server, number))
    }

    fn new(state: State, loaded: Loaded, folder: Folder, server: Remote, number: i64) -> Self {
        Self {
            server,
            number,
            folder,
            state,
            synced: loaded.synced,
            remote: loaded.remote,
            cursor: loaded.cursor,
            sent: loaded.sent,
            pending: loaded.pending,
            is_restarted: true,
            is_outdated: false,
            asides: VecDeque::new(),
            held: Held::default(),
            downloads: VecDeque::new(),
            uploads: VecDeque::new(),
            is_upload_next: true,
            left_out: false,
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
        server: Remote,
        number: i64,
    ) -> Result<Plan, Error> {
        check_place(state, path).map_err(Error::Disk)?;
        let look = || {
            let (state, mut loaded) = State::look(state)?;
            let folder = open_folder(path, &mut loaded)?;
            Ok((state, loaded, folder))
        };
        // Reading all files can take hours, and nobody has to wait for that.
        let (held, loaded, mut folder) = look().map_err(Error::Disk)?;
        drop(held);
        folder.only_look(BTreeMap::new());
        let scanned = folder.scan(&loaded.synced, &loaded.remote, &mut |_| new_id());
        scanned.map_err(Error::Disk)?;
        let (contents, mut cursor) = (folder.contents(), loaded.cursor);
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
        let (state, loaded, mut folder) = look().map_err(Error::Disk)?;
        folder.only_look(contents);
        let mut device = Self::new(state, loaded, folder, server, number);
        device.scan()?;
        device.recognise_changes()?;
        if is_restored && away.is_none() {
            device.compare(entries)?;
        } else {
            let known = usize::try_from(device.cursor.seen - cursor.seen).unwrap_or_default();
            device.receive(entries.into_iter().skip(known).collect())?;
        }
        let local = device.pretend_asides()?;
        let target = after(device.folder.local(), &device.downloads);
        let remote_target = after(&device.remote, &device.uploads);
        Ok(Plan::new(
            away,
            (&device.remote, &remote_target),
            (&local, &target),
        ))
    }

    /// Plans as if everything had got out of the way that has to. Returns the folder as it is.
    fn pretend_asides(&mut self) -> Result<Tree, Error> {
        let mut local = None;
        loop {
            self.plan()?;
            let asides = mem::take(&mut self.asides);
            // This changes only what is known about the folder, and scans it again.
            if let Some(aside) = asides.iter().find(|aside| is_new_id(&aside.op)) {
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
        let (local, ignored) = (self.folder.local(), self.folder.ignored());
        match engine::merge(&mut self.synced, &self.remote, local, ignored, &self.held) {
            Ok(merged) => {
                let on_disk = engine::with_ignored(&self.synced, &merged, local, ignored);
                self.downloads = engine::plan(local, &on_disk).into();
                self.uploads = engine::plan(&self.remote, &merged).into();
            }
            Err(asides) => self.asides = asides.into(),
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

    /// Others still have `id`, or have it back. What is here is something else from now on.
    fn give_new_id(&mut self, id: FileId) {
        let new = new_id();
        self.folder.change_id(id, new);
        self.synced.separate(id, new);
    }

    /// Asks the server what changed, after it did everything in `batch`.
    fn send(&mut self, batch: &Batch) -> Result<(), Error> {
        self.sent += 1;
        self.state.set_sent(self.sent);
        if !batch.is_empty() {
            self.pending = batch.iter().map(|(op, _)| op.clone()).collect();
            self.state.set_pending(&self.pending);
        }
        self.commit()?;
        match self.server.sync(self.sent, self.cursor, batch) {
            Err(Error::Refused(Refusal::Ahead)) => {
                let journal = self.server.look(Cursor::START)?;
                self.compare(journal)
            }
            entries => self.receive(entries?),
        }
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

        let before = self.synced.clone();
        // Of what was deleted since then, something may still be here, but ignored. It is something else.
        let is_ignored = |id| self.folder.ignored().contains(&id);
        let is_other = |id| self.folder.local().get(id).is_none() || is_ignored(id);
        let is_deleted = |id| self.synced.get(id).is_none() && self.remote.get(id).is_none();
        let ids = common.iter().map(|(id, _)| id);
        let others = ids.filter(|&id| is_deleted(id) && self.folder.knows(id) && is_other(id));
        for id in others.collect::<Vec<_>>() {
            self.give_new_id(id);
        }
        let ops = journal.iter().map(|(_, op)| op);
        let local = self.folder.local();
        self.synced.rewind(&self.remote, local, &common, ops);
        self.note_changes(&before);

        let lost = mem::replace(&mut self.remote, common);
        for (id, _) in lost.iter().chain(self.remote.iter()) {
            self.state.set_remote(id, &self.remote);
        }
        self.state.rewind(self.cursor, cursor);
        self.cursor = cursor;
        self.receive(later)?;
        self.scan()
    }

    /// `entries` are those of the journal after `cursor`.
    fn receive(&mut self, entries: Vec<(i64, Op)>) -> Result<(), Error> {
        let own = entries.iter().filter(|(device, _)| *device == self.number);
        let own: Vec<_> = own.map(|(_, op)| op).collect();
        if !own.is_empty() && !own.into_iter().eq(&self.pending) {
            // What it did is not in the folder either, or has other ids, and would look deleted.
            let message = "the server knows more about this device than the device itself, maybe \
                           because it was restored from a backup. It has to log in as a new one";
            return Err(Error::Disk(io::Error::new(ErrorKind::InvalidData, message)));
        }
        if !self.pending.is_empty() {
            self.pending.clear();
            self.state.set_pending(&self.pending);
        }
        for entry in entries {
            let cursor = self.cursor.after(&entry);
            let (device, op) = entry;
            follow(&mut self.remote, &op)?;
            self.cursor = cursor;
            self.state.set_remote(op.id(), &self.remote);
            self.state.set_cursor(self.cursor);
            if device == self.number {
                // Not known yet if the answer to the upload got lost. The folder has or had it, so
                // from here on only what the user does later counts as a change.
                self.synced.apply(&op);
                self.state.set_synced(op.id(), &self.synced);
                self.is_outdated |=
                    matches!(op, Op::Delete { id } if self.folder.local().get(id).is_some());
                if self.uploads.front() == Some(&op) {
                    self.uploads.pop_front();
                    continue;
                }
            }
            self.forget_plans();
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
        Ok(false)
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
            let name = node.map_or("", |node| &node.name);
            *error = io::Error::new(error.kind(), format!("{name:?}: {error}"));
        }
        self.problem.get_or_insert(reason);
        false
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
        names(tree, id).join("/")
    }

    /// Copies or renames something in the folder only, as if the user had done it. False if that is not
    /// possible now.
    fn set_aside(&mut self, Aside { id, op }: &Aside) -> Result<bool, Error> {
        if is_new_id(op) {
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
        let is_copy = matches!(op, Op::Create { .. });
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
            let Some(mut file) = self.folder.read(*id)? else {
                return Ok(false);
            };
            match apply(&mut self.folder, &mut self.state, op, &mut file, true) {
                // Changed while it was copied.
                Err(error) if error.kind() == ErrorKind::InvalidData => Ok(false),
                result => result,
            }
        };
        match set_aside() {
            Ok(is_done) => Ok(is_done || self.scan_again(*id)?),
            Err(error) => Ok(self.leave_out(*id, Error::Disk(error))),
        }
    }

    /// Sends the next operation, or all of a detour at once. False if that is left out.
    fn upload(&mut self) -> Result<bool, Error> {
        let len = engine::batch_len(&self.uploads);
        let ops: Vec<_> = self.uploads.iter().take(len).cloned().collect();
        let is_allowed = ops.iter().all(|op| self.held.allows_remote(op));
        let is_sent = if !is_allowed || self.left_out && !is_possible(&self.remote, &ops) {
            ops.iter().for_each(|op| self.let_wait(op));
            false
        } else {
            self.send_ops(ops)?
        };
        if !is_sent {
            self.uploads.drain(..len);
        }
        Ok(is_sent)
    }

    fn send_ops(&mut self, ops: Vec<Op>) -> Result<bool, Error> {
        let mut batch = Batch::new();
        let mut files = Vec::new();
        for op in ops {
            let mut hashes = Vec::new();
            if let Some(content) = op.content() {
                let id = op.id();
                let mut read = || {
                    let Some(file) = self.folder.read(id)? else {
                        return Ok(None);
                    };
                    Ok(cut(&file, content)?.map(|hashes| (file, hashes)))
                };
                match read() {
                    Ok(Some((file, chunks))) => {
                        files.push((id, file));
                        hashes = chunks;
                    }
                    Ok(None) => return self.scan_again(id),
                    Err(error) => return Ok(self.leave_out(id, Error::Disk(error))),
                }
            }
            batch.push((op, hashes));
        }
        let missing = match self.send(&batch) {
            Err(Error::Refused(Refusal::Missing(missing))) => missing,
            result => return result.map(|()| true),
        };
        for (_, file) in &mut files {
            file.rewind().map_err(Error::Disk)?;
            for chunk in storage::chunks(file) {
                let chunk = chunk.map_err(Error::Disk)?;
                if missing.contains(&blake3::hash(&chunk)) {
                    self.server.put(&chunk)?;
                }
            }
        }
        match (self.send(&batch), files.first()) {
            // Changed after it was cut.
            (Err(Error::Refused(Refusal::Missing(_))), Some((id, _))) => self.scan_again(*id),
            (result, _) => result.map(|()| true),
        }
    }

    /// Does the next operation in the folder. False if that is left out.
    fn download(&mut self) -> Result<bool, Error> {
        let Some(op) = self.downloads.pop_front() else {
            return Ok(false);
        };
        let id = op.id();
        // Something further back may make room.
        if !self.held.allows_local(&op) || self.left_out && self.folder.local().check(&op).is_err()
        {
            self.let_wait(&op);
            return Ok(false);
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

/// Whether `op`, which gets something out of the way, only gives a folder another id.
fn is_new_id(op: &Op) -> bool {
    matches!(
        op,
        Op::Create {
            kind: Kind::Folder,
            ..
        }
    )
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

/// The chunks of a file, unless it has another content by now.
fn cut(file: &File, content: Content) -> io::Result<Option<Vec<Hash>>> {
    let mut hasher = Hasher::new();
    let mut hashes = Vec::new();
    for chunk in storage::chunks(file) {
        let chunk = chunk?;
        hasher.update(&chunk);
        hashes.push(blake3::hash(&chunk));
    }
    Ok((hasher.finalize() == content.0).then_some(hashes))
}

/// What is left of a download.
#[derive(Default)]
struct Chunks {
    hashes: vec::IntoIter<Hash>,
    current: io::Cursor<Vec<u8>>,
    /// Why it stopped.
    error: Option<Error>,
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
                Some(hash) => self.server.get(&hash).map(Some),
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
