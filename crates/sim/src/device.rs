use std::collections::{BTreeMap, BTreeSet, VecDeque};

use engine::{Aside, FileId, Node, Op, Synced, Tree};
use oorandom::Rand64;

use crate::{
    Engine,
    disk::{Disk, Entry},
    path, server,
};
use server::{Answer, Fault, Request, Server};

/// A device that runs the engine: it scans the disk, asks the server for changes and does what
/// the engine plans.
pub struct Device {
    engine: Engine,
    id: usize,
    synced: Synced,
    /// The server, up to the entry `seen` of its journal.
    remote: Tree,
    seen: usize,
    /// The number of the last request.
    sent: u64,
    /// The disk at the last scan. The user may have changed it since.
    local: Tree,
    /// What is left to get out of the way before anything is planned.
    asides: VecDeque<Aside>,
    /// The files whose copy did not fit on the disk. The plan does without it, but must not replace
    /// them.
    held: BTreeSet<FileId>,
    /// What is left of the plans for both sides.
    downloads: VecDeque<Op>,
    uploads: VecDeque<Op>,
    /// Something in this plan did not fit on the disk, so what relies on it is not possible either.
    /// It comes back with the next plan.
    left_out: bool,
}

impl Device {
    pub fn new(id: usize, engine: Engine) -> Self {
        Self {
            engine,
            id,
            synced: Synced::default(),
            remote: Tree::default(),
            seen: 0,
            sent: 0,
            local: Tree::default(),
            asides: VecDeque::new(),
            held: BTreeSet::new(),
            downloads: VecDeque::new(),
            uploads: VecDeque::new(),
            left_out: false,
        }
    }

    pub fn scan(&mut self, disk: &Disk) -> Result<(), String> {
        self.local = Tree::default();
        self.forget_plans();
        let mut folders = BTreeMap::from([("", FileId::ROOT)]);
        for (path, entry) in disk.iter() {
            let (parent, name) = path.rsplit_once('/').unwrap_or(("", path));
            folders.insert(path, entry.id);
            let create = Op::Create {
                id: entry.id,
                parent: folders[parent],
                name: name.into(),
                kind: server::kind(entry.bytes.as_deref()),
            };
            self.local
                .apply(&create)
                .map_err(|error| format!("engine refused {path:?} from the disk: {error:?}"))?;
        }
        Ok(())
    }

    /// The process was killed and starts again. `synced`, `remote`, `seen` and `sent` were stored.
    ///
    /// The last change of the disk may not be in `synced`. The engine notices that both sides are
    /// alike, but only until the user changes that file, so it has to look at once.
    pub fn restart(&mut self, disk: &Disk) -> Result<(), String> {
        self.scan(disk)?;
        self.plan();
        Ok(())
    }

    fn plan(&mut self) {
        self.left_out = false;
        match (self.engine.merge)(&mut self.synced, &self.remote, &self.local, &self.held) {
            Ok(merged) => {
                self.downloads = (self.engine.plan)(&self.local, &merged).into();
                self.uploads = (self.engine.plan)(&self.remote, &merged).into();
            }
            Err(asides) => self.asides = asides.into(),
        }
    }

    /// Asks the server what changed.
    pub fn pull(
        &mut self,
        server: &mut Server,
        kept: &mut BTreeSet<Vec<u8>>,
        fault: Option<Fault>,
    ) -> Result<(), String> {
        self.send(Vec::new(), server, kept, fault)
    }

    fn send(
        &mut self,
        batch: Vec<(Op, Option<Vec<u8>>)>,
        server: &mut Server,
        kept: &mut BTreeSet<Vec<u8>>,
        fault: Option<Fault>,
    ) -> Result<(), String> {
        self.sent += 1;
        let request = Request {
            device: self.id,
            number: self.sent,
            seen: self.seen,
            batch,
        };
        match server.send(request, kept, fault)? {
            Some(answer) => self.receive(&answer),
            None => Ok(()),
        }
    }

    pub fn receive(&mut self, answer: &Answer) -> Result<(), String> {
        if answer.seen != self.seen {
            // A later answer was faster.
            return Ok(());
        }
        for (device, op) in &answer.entries {
            self.remote
                .apply(op)
                .map_err(|error| format!("engine refused {op:?} from the server: {error:?}"))?;
            self.seen += 1;
            let is_own = *device == self.id;
            if is_own {
                // Not known yet if the answer to the upload got lost. The disk has or had it, so
                // from here on only what the user does later counts as a change.
                self.synced.apply(op);
            }
            if is_own && self.uploads.front() == Some(op) {
                self.uploads.pop_front();
            } else {
                self.forget_plans();
            }
        }
        Ok(())
    }

    fn forget_plans(&mut self) {
        self.asides.clear();
        self.held.clear();
        self.downloads.clear();
        self.uploads.clear();
    }

    /// Does the next step, on either side. False if there is none, or if what is left does not fit
    /// on the disk.
    pub fn sync_one(
        &mut self,
        disk: &mut Disk,
        server: &mut Server,
        kept: &mut BTreeSet<Vec<u8>>,
        rng: &mut Rand64,
        fault: Option<Fault>,
    ) -> Result<bool, String> {
        if self.asides.is_empty() && self.downloads.is_empty() && self.uploads.is_empty() {
            self.forget_plans();
            self.plan();
        }
        let fits = |op: &Op| {
            let needs_space = matches!(op, Op::Create { .. } | Op::Edit { .. });
            fault != Some(Fault::DiskFull) || !needs_space
        };
        while let Some(aside) = self.asides.pop_front() {
            if fits(&aside.op) {
                self.set_aside(&aside, disk)?;
                return Ok(true);
            }
            self.held.insert(aside.id);
            if self.asides.is_empty() {
                self.plan();
            }
        }
        // Neither side waits for the other.
        let is_download = self.uploads.is_empty() || rng.rand_range(0..2) == 0;
        while is_download && let Some(op) = self.downloads.pop_front() {
            // Something further back may make room.
            let is_held = self.held.contains(&server::id(&op)) && !matches!(op, Op::Move { .. });
            if is_held || !fits(&op) {
                self.left_out = true;
            } else if self.download(&op, disk, server, kept, fault)? {
                return Ok(true);
            }
        }
        if self.uploads.is_empty() {
            return Ok(false);
        }
        self.upload(disk, server, kept, fault)?;
        Ok(true)
    }

    /// Copies or renames something on the disk only, as if the user had done it.
    fn set_aside(&mut self, aside: &Aside, disk: &mut Disk) -> Result<(), String> {
        let is_current = self.is_current(aside.id, disk);
        let old_path = path(&self.local, aside.id);
        self.local
            .apply(&aside.op)
            .map_err(|error| format!("engine refused {aside:?}: {error:?}"))?;
        let id = server::id(&aside.op);
        let new_path = path(&self.local, id);
        if !is_current || disk.get(&new_path).is_some() {
            // The user was faster.
            return self.scan(disk);
        }
        if id == aside.id {
            disk.relocate(&old_path, &new_path);
        } else {
            let bytes = disk.get(&old_path).and_then(|entry| entry.bytes.clone());
            disk.put(new_path, Entry { id, bytes });
        }
        Ok(())
    }

    /// Sends the next operation, or all of a detour at once.
    fn upload(
        &mut self,
        disk: &Disk,
        server: &mut Server,
        kept: &mut BTreeSet<Vec<u8>>,
        fault: Option<Fault>,
    ) -> Result<(), String> {
        let len = engine::batch_len(&self.uploads);
        let mut batch = Vec::new();
        for op in self.uploads.iter().take(len) {
            let content = server::content(op);
            let mut bytes = None;
            if content.is_some() {
                let entry = disk.get(&path(&self.local, server::id(op)));
                bytes = entry.and_then(|entry| entry.bytes.as_deref());
                if bytes.map(server::hash) != content {
                    // Changed, moved or gone since the scan.
                    return self.scan(disk);
                }
            }
            if let Op::Delete { id } = op
                && let Some(node) = self.local.get(*id)
            {
                return Err(format!("{op:?}, but the user still has {:?}", node.name));
            }
            batch.push((op.clone(), bytes.map(<[u8]>::to_vec)));
        }
        self.send(batch, server, kept, fault)
    }

    /// False, without any effect, if `op` relies on something that was left out.
    fn download(
        &mut self,
        op: &Op,
        disk: &mut Disk,
        server: &Server,
        kept: &BTreeSet<Vec<u8>>,
        fault: Option<Fault>,
    ) -> Result<bool, String> {
        let id = server::id(op);
        if let Op::Delete { .. } = op
            && let Some(node) = self.remote.get(id)
        {
            return Err(format!("{op:?}, but the server still has {:?}", node.name));
        }
        let old_path = path(&self.local, id);
        let mut is_current = match op {
            Op::Create { .. } => true,
            Op::Edit { .. } => self.is_current(id, disk) && self.is_kept(id, disk),
            Op::Move { .. } | Op::Delete { .. } => self.is_current(id, disk),
        };
        match self.local.apply(op) {
            Ok(()) => {}
            Err(_) if self.left_out => return Ok(false),
            Err(error) => return Err(format!("engine refused {op:?}: {error:?}")),
        }
        let new_path = path(&self.local, id);
        is_current &= match op {
            Op::Create { parent, .. } | Op::Move { parent, .. } => {
                self.is_current(*parent, disk) && disk.get(&new_path).is_none()
            }
            Op::Edit { .. } => true,
            Op::Delete { .. } => disk.is_empty_folder(&old_path),
        };
        if !is_current {
            // The user was faster. Whatever is there now must not be touched.
            return self.scan(disk).map(|()| true);
        }
        let bytes = match server::content(op) {
            Some(content) => Some(server.read(content).ok_or("server lost a file")?.to_vec()),
            None => None,
        };
        let replaced = match op {
            Op::Create { .. } | Op::Edit { .. } => disk.put(new_path, Entry { id, bytes }),
            Op::Move { .. } => {
                disk.relocate(&old_path, &new_path);
                None
            }
            Op::Delete { .. } => disk.remove(&old_path),
        };
        if fault != Some(Fault::Killed) {
            self.synced.apply(op);
        }
        match replaced.and_then(|entry| entry.bytes) {
            Some(bytes) if !kept.contains(&bytes) && !disk.has(&bytes) => {
                Err(format!("lost {bytes:?}, which was never sent, to {op:?}"))
            }
            _ => Ok(true),
        }
    }

    /// Whether the content of `id` is on the server or in another file on the disk. A conflict copy
    /// was there when the plan was made, but the user may have changed it since.
    fn is_kept(&self, id: FileId, disk: &Disk) -> bool {
        let kind = |node: Option<&Node>| node.map(|node| node.kind);
        let content = kind(self.local.get(id));
        let has_content = |node| kind(Some(node)) == content;
        kind(self.synced.get(id)) == content
            || self.remote.iter().any(|(_, node)| has_content(node))
            || self.local.iter().any(|(other, node)| {
                other != id && has_content(node) && self.is_current(other, disk)
            })
    }

    /// Whether the disk still has `id` where and as it was at the last scan.
    fn is_current(&self, id: FileId, disk: &Disk) -> bool {
        let entry = disk.get(&path(&self.local, id));
        id == FileId::ROOT
            || entry.is_some_and(|entry| {
                let kind = server::kind(entry.bytes.as_deref());
                entry.id == id && self.local.get(id).map(|node| node.kind) == Some(kind)
            })
    }
}
