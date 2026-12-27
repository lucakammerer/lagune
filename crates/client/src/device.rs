//! Syncs a folder with the server.

use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    fs::{self, File},
    io::{self, ErrorKind, Read, Seek},
    path::Path,
    thread,
    time::{Duration, Instant, SystemTime},
    vec,
};

use blake3::{Hash, Hasher};
use engine::{Aside, Content, FileId, Held, Kind, Node, Op, RULE_FILES, Synced, Tree};
use protocol::{Batch, Refusal};

use crate::{Error, Folder, Remote, folder::names, state::State};

/// The least time from one sync to the next. What a program saves within this time is sent once, and one
/// that saves all the time does not keep the device busy.
const REST: Duration = Duration::from_millis(500);

/// Called after every sync and when a pause begins, and without a result before each step of a sync.
pub type Report<'a> = dyn FnMut(&Device, Option<&Result<(), Error>>) + 'a;

/// How often a running device does what no event asks for.
pub struct Pace {
    /// Syncs: others may have changed something, and not every change in the folder causes an event.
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
    /// The server, up to the entry `seen` of its journal.
    remote: Tree,
    seen: i64,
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
    /// If the state is in the synced folder, if another process uses it, or if the folder is not the
    /// one that was synced with it before, for example because its disk is not mounted.
    pub fn open(state: &Path, folder: &Path, server: Remote, number: i64) -> io::Result<Self> {
        let within = fs::canonicalize(state.parent().unwrap_or(state))?;
        if within.starts_with(fs::canonicalize(folder)?) {
            let message = format!("{state:?} is in the synced folder, so it would be sent too");
            return Err(io::Error::new(ErrorKind::InvalidInput, message));
        }
        let (state, loaded) = State::open(state)?;
        let folder = match loaded.mark {
            Some(mark) => Folder::open_again(folder, mark, loaded.keys)?,
            None => Folder::open(folder)?,
        };
        Ok(Self {
            server,
            number,
            folder,
            state,
            synced: loaded.synced,
            remote: loaded.remote,
            seen: loaded.seen,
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
        })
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
        self.began = SystemTime::now();
        self.interrupted.clear();
        self.scan()?;
        if self.is_restarted {
            // The last change of the folder may not be in `synced`. The engine notices that both sides
            // are alike, but only until the user changes that file, so it has to look at once. The
            // first scan did not know that yet.
            let before = self.synced.clone();
            self.synced.restarted(&self.remote, self.folder.local());
            self.note_changes(&before);
            self.plan()?;
            self.scan()?;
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
        self.commit()?;
        self.problem.take().map_or(Ok(()), Err)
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
        loop {
            let paused = self.server.check_pause();
            if paused.is_err() {
                report(self, Some(&paused));
                while self.server.check_pause().is_err() {
                    thread::sleep(REST);
                }
            }
            let result = self.sync_and_report(&mut |device| report(device, None));
            report(self, Some(&result));
            match result {
                Err(error @ Error::Refused(Refusal::Denied)) => return error,
                Err(Error::Paused) => continue,
                _ => {}
            }
            thread::sleep(REST);
            self.folder.wait(pace.scan);
            if verified.elapsed() >= pace.verification {
                self.folder.verify();
                verified = Instant::now();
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
        let entries = self.server.sync(self.sent, self.seen, batch)?;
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
        for (device, op) in entries {
            self.remote.apply(&op).map_err(|error| {
                let message = format!("the server did what is not possible: {op:?}, {error:?}");
                io::Error::new(ErrorKind::InvalidData, message)
            })?;
            self.seen += 1;
            self.state.set_remote(op.id(), &self.remote, self.seen);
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
        if self.changes_left() > 0 {
            self.server.check_pause()?;
        }
        while let Some(aside) = self.asides.pop_front() {
            if self.set_aside(&aside)? {
                return Ok(true);
            }
            self.held.insert(&aside);
            if self.asides.is_empty() {
                self.plan()?;
            }
        }
        // Neither side waits for the other.
        while !self.downloads.is_empty() || !self.uploads.is_empty() {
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
        let is_copy = match op {
            Op::Create {
                id: new,
                kind: Kind::Folder,
                ..
            } => {
                let is_current = self.folder.is_current(*id).map_err(Error::Disk)?;
                if !is_current {
                    return self.scan_again(*id);
                }
                let before = self.synced.clone();
                self.folder.change_id(*id, *new);
                self.synced.change_id(*id, *new);
                self.synced.apply(op);
                self.note_changes(&before);
                self.scan()?;
                return Ok(true);
            }
            Op::Create { .. } => true,
            _ => false,
        };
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

/// Nothing else ever has it.
fn new_id() -> FileId {
    let mut bytes = [0; 16];
    getrandom::fill(&mut bytes).expect("the system has random numbers");
    FileId(u128::from_ne_bytes(bytes))
}
