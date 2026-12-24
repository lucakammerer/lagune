use std::collections::{BTreeMap, BTreeSet};

use engine::{Content, FileId, Kind, Op, Tree};
use oorandom::Rand64;

/// What can go wrong in one step of a device.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fault {
    RequestLost,
    /// It arrives when the device has long given up on it, or never.
    RequestLate,
    /// The server did what it was asked to, but the device does not know.
    AnswerLost,
    AnswerLate,
    DiskFull,
    /// The process is killed after its change of the disk or its request, before it records that.
    Killed,
}

/// Asks what happened since the device knew `seen` entries of the journal.
pub struct Request {
    pub device: usize,
    /// Higher than that of every earlier request of this device.
    pub number: u64,
    pub seen: usize,
    /// What the server should do before, all at once, each with the bytes that belong to its
    /// content.
    pub batch: Vec<(Op, Option<Vec<u8>>)>,
}

/// Everything that happened after entry `seen` of the journal, and which device did it.
pub struct Answer {
    pub device: usize,
    pub seen: usize,
    pub entries: Vec<(usize, Op)>,
}

enum Message {
    Request(Request),
    Answer(Answer),
}

/// The server, in memory, and the network. It keeps every version of every file.
#[derive(Default)]
pub struct Server {
    tree: Tree,
    /// Everything that ever happened, in order, and which device did it.
    journal: Vec<(usize, Op)>,
    chunks: BTreeMap<[u8; 32], Vec<u8>>,
    /// The highest number of a request from each device.
    latest: BTreeMap<usize, u64>,
    late: Vec<Message>,
}

impl Server {
    /// Sends a request and waits for the answer. `None` if there is none in time. Bytes that the
    /// server accepted go to `kept`, because from then on it must never lose them.
    pub fn send(
        &mut self,
        request: Request,
        kept: &mut BTreeSet<Vec<u8>>,
        fault: Option<Fault>,
    ) -> Result<Option<Answer>, String> {
        match fault {
            Some(Fault::RequestLost) => return Ok(None),
            Some(Fault::RequestLate) => {
                self.late.push(Message::Request(request));
                return Ok(None);
            }
            _ => {}
        }
        let answer = self.handle(request, kept)?;
        match fault {
            Some(Fault::AnswerLost | Fault::Killed) => return Ok(None),
            Some(Fault::AnswerLate) => {
                self.late.push(Message::Answer(answer));
                return Ok(None);
            }
            _ => {}
        }
        Ok(Some(answer))
    }

    pub fn has_late(&self) -> bool {
        !self.late.is_empty()
    }

    /// Any of the late messages arrives. Returns it if it is for a device.
    pub fn deliver_late(
        &mut self,
        kept: &mut BTreeSet<Vec<u8>>,
        rng: &mut Rand64,
    ) -> Result<Option<Answer>, String> {
        if self.late.is_empty() {
            return Ok(None);
        }
        let index = rng.rand_range(0..self.late.len() as u64) as usize;
        match self.late.swap_remove(index) {
            Message::Request(request) => self.handle(request, kept).map(|_| None),
            Message::Answer(answer) => Ok(Some(answer)),
        }
    }

    /// Applies the batch, unless the device has not seen the whole journal: it may be about to undo
    /// what it does not know. Nor if a later request was faster: the device gave up on this one, and
    /// its user may have taken the change back.
    fn handle(&mut self, request: Request, kept: &mut BTreeSet<Vec<u8>>) -> Result<Answer, String> {
        let Request {
            device,
            number,
            seen,
            mut batch,
        } = request;
        let latest = self.latest.entry(device).or_default();
        let is_overtaken = number <= *latest;
        *latest = number.max(*latest);
        if is_overtaken || seen != self.journal.len() {
            batch.clear();
        }
        for (op, bytes) in batch {
            if content(&op) != bytes.as_deref().map(hash) {
                return Err(format!("server refused {op:?}: wrong bytes"));
            }
            self.tree
                .apply(&op)
                .map_err(|error| format!("server refused {op:?}: {error:?}"))?;
            if let (Some(Content(hash)), Some(bytes)) = (content(&op), bytes) {
                kept.insert(bytes.clone());
                self.chunks.insert(hash, bytes);
            }
            self.journal.push((device, op));
        }
        Ok(Answer {
            device,
            seen,
            entries: self.journal[seen..].to_vec(),
        })
    }

    pub fn has(&self, id: FileId) -> bool {
        self.tree.get(id).is_some()
    }

    pub fn had(&self, id: FileId) -> bool {
        let mut ops = self.journal.iter().map(|(_, op)| op);
        ops.any(|op| self::id(op) == id)
    }

    /// Whether `id` is here, but was deleted before.
    pub fn has_returned(&self, id: FileId) -> bool {
        let mut ops = self.journal.iter().map(|(_, op)| op);
        self.has(id) && ops.any(|op| *op == Op::Delete { id })
    }

    /// Whether `id` or something with this name in `parent` was ever here.
    pub fn has_seen(&self, id: FileId, parent: FileId, name: &str) -> bool {
        self.journal.iter().any(|(_, op)| match op {
            Op::Create {
                parent: old_parent,
                name: old_name,
                ..
            }
            | Op::Move {
                parent: old_parent,
                name: old_name,
                ..
            } => self::id(op) == id || (*old_parent, &**old_name) == (parent, name),
            Op::Edit { .. } | Op::Delete { .. } => false,
        })
    }

    pub fn read(&self, content: Content) -> Option<&[u8]> {
        self.chunks.get(&content.0).map(Vec::as_slice)
    }

    /// Everything by path. A folder has no bytes.
    pub fn paths(&self) -> BTreeMap<String, Option<&[u8]>> {
        let entries = self.tree.iter().map(|(id, node)| {
            let bytes = match node.kind {
                Kind::File(content) => self.read(content),
                Kind::Folder => None,
            };
            (crate::path(&self.tree, id), bytes)
        });
        entries.collect()
    }
}

/// The content that `op` gives a file.
pub fn content(op: &Op) -> Option<Content> {
    match op {
        Op::Create {
            kind: Kind::File(content),
            ..
        }
        | Op::Edit { content, .. } => Some(*content),
        _ => None,
    }
}

pub fn kind(bytes: Option<&[u8]>) -> Kind {
    bytes.map_or(Kind::Folder, |bytes| Kind::File(hash(bytes)))
}

pub fn hash(bytes: &[u8]) -> Content {
    Content(blake3::hash(bytes).into())
}

/// The file or folder that `op` is about.
pub fn id(op: &Op) -> FileId {
    match op {
        Op::Create { id, .. } | Op::Edit { id, .. } | Op::Move { id, .. } | Op::Delete { id } => {
            *id
        }
    }
}
