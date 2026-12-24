use std::collections::{BTreeMap, BTreeSet, VecDeque};

use engine::{
    Aside, FileId, IgnoreFiles, Kind, Node, Op, RULE_FILES, Rules, Scan, Synced, Tracked, Tree,
};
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
    /// What is not synced. If it is a folder, it is empty in `local`, because nobody looked into it.
    ignored: BTreeSet<FileId>,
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
            ignored: BTreeSet::new(),
            asides: VecDeque::new(),
            held: BTreeSet::new(),
            downloads: VecDeque::new(),
            uploads: VecDeque::new(),
            left_out: false,
        }
    }

    pub fn scan(&mut self, disk: &Disk) -> Result<(), String> {
        self.local = Tree::default();
        self.ignored.clear();
        self.forget_plans();
        let scan = Scan::new(&self.synced, &self.remote);
        let rules = Rules::new(ignore_files("", disk)?);
        let mut folders = BTreeMap::from([("", (FileId::ROOT, rules))]);
        for (path, entry) in disk.iter() {
            let (parent, name) = path.rsplit_once('/').unwrap_or(("", path));
            let Some((parent, rules)) = folders.get(parent) else {
                continue; // It is in an ignored folder.
            };
            let (id, parent) = (entry.id, *parent);
            let create = Op::Create {
                id,
                parent,
                name: name.into(),
                kind: server::kind(entry.bytes.as_deref()),
            };
            self.local
                .apply(&create)
                .map_err(|error| format!("engine refused {path:?} from the disk: {error:?}"))?;
            let is_folder = entry.bytes.is_none();
            if scan.is_ignored(rules, id, parent, name, is_folder) {
                self.ignored.insert(id);
            } else if is_folder {
                let rules = rules.enter(name, ignore_files(path, disk)?);
                folders.insert(path, (id, rules));
            }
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
        let (synced, local, ignored) = (&mut self.synced, &self.local, &self.ignored);
        match (self.engine.merge)(synced, &self.remote, local, ignored, &self.held) {
            Ok(merged) => {
                let on_disk = engine::with_ignored(synced, &merged, local, ignored);
                self.downloads = (self.engine.plan)(local, &on_disk).into();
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
        let is_full = fault == Some(Fault::DiskFull);
        let fits = |op: &Op| !is_full || !matches!(op, Op::Create { .. } | Op::Edit { .. });
        while let Some(aside) = self.asides.pop_front() {
            // If an ignored folder gets another id, that needs no space.
            if !is_full || server::content(&aside.op).is_none() {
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
        if let Op::Create { id, kind, .. } = aside.op
            && kind == Kind::Folder
        {
            if is_current {
                disk.put(old_path, Entry { id, bytes: None });
                self.synced.change_id(aside.id, id);
            }
            return self.scan(disk);
        }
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
                && !self.ignored.contains(id)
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
        let mut changes_rules = self.has_rules(id);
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
        changes_rules |= self.has_rules(id);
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
        if changes_rules {
            self.scan(disk)?;
        }
        match replaced.and_then(|entry| entry.bytes) {
            Some(bytes) if !kept.contains(&bytes) && !disk.has(&bytes) => {
                Err(format!("lost {bytes:?}, which was never sent, to {op:?}"))
            }
            _ => Ok(true),
        }
    }

    /// Whether `id` says what is ignored.
    fn has_rules(&self, id: FileId) -> bool {
        let node = self.local.get(id);
        node.is_some_and(|node| RULE_FILES.contains(&&*node.name))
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

/// What decides in the folder at `path` about everything in it.
fn ignore_files<'a>(path: &str, disk: &'a Disk) -> Result<IgnoreFiles<'a>, String> {
    let within = match path {
        "" => String::new(),
        _ => format!("{path}/"),
    };
    let read = |name: &str| {
        let entry = disk.get(&format!("{within}{name}"));
        entry.and_then(|entry| entry.bytes.as_deref())
    };
    let [gitignore, cloudignore] = RULE_FILES.map(|name| read(name).unwrap_or_default());
    let mut repository = None;
    if disk.get(&format!("{within}.git")).is_some() {
        let tracked = read(".git/index").map_or(Some(Tracked::default()), Tracked::parse);
        repository = Some(tracked.ok_or_else(|| format!("damaged index in {path:?}"))?);
    }
    Ok(IgnoreFiles {
        gitignore,
        cloudignore,
        repository,
    })
}
