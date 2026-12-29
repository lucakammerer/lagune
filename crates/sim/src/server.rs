use std::collections::{BTreeMap, BTreeSet};

use engine::{Content, FileId, Kind, Op, Tree};
use oorandom::Rand64;
use protocol::Cursor;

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
    /// Nothing on the disk gets a new name, as in a folder that its user may not write to.
    NamesFail,
    /// The process is killed after its change of the disk or its request, before it records that.
    Killed,
}

/// Asks what happened after what the device has seen of the journal.
pub struct Request {
    pub device: usize,
    /// Higher than that of every earlier request of this device.
    pub number: u64,
    pub seen: Cursor,
    /// What the server should do before, all at once, each with the bytes that belong to its
    /// content.
    pub batch: Vec<(Op, Option<Vec<u8>>)>,
}

/// Everything that happened after `seen`, and which device did it. `None` if that is not in the
/// journal, because the server was restored from a backup.
pub struct Answer {
    pub device: usize,
    pub seen: Cursor,
    pub entries: Option<Vec<(i64, Op)>>,
}

enum Message {
    Request(Request),
    Answer(Answer),
}

/// The server, in memory, and the network. It keeps every version of every file.
#[derive(Default)]
pub struct Server {
    data: Data,
    late: Vec<Message>,
    /// The ends of the journal that were lost when it was restored.
    lost: Vec<(i64, Op)>,
}

/// Everything that a real server stores, and that is in its backup.
#[derive(Clone, Default)]
pub struct Data {
    tree: Tree,
    /// Everything that ever happened, in order, and which device did it.
    journal: Vec<(i64, Op)>,
    /// One after every entry.
    cursors: Vec<Cursor>,
    chunks: BTreeMap<[u8; 32], Vec<u8>>,
    /// The highest number of a request from each device.
    latest: BTreeMap<usize, u64>,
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

    pub fn show(&self) -> String {
        show(&self.data.tree)
    }

    pub fn back_up(&self) -> Data {
        self.data.clone()
    }

    /// What is on its way stays so.
    pub fn restore(&mut self, backup: Data) {
        let old = std::mem::replace(&mut self.data, backup);
        self.lost.extend(old.journal);
    }

    /// Whether it does not know any more what a device has seen, or may have planned to get.
    pub fn was_restored(&self) -> bool {
        !self.lost.is_empty()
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
        let data = &mut self.data;
        let latest = data.latest.entry(device).or_default();
        let is_overtaken = number <= *latest;
        *latest = number.max(*latest);
        let mut end = data.cursors.last().copied().unwrap_or(Cursor::START);
        let len = seen.seen as usize;
        let known = match len.checked_sub(1) {
            Some(last) => data.cursors.get(last).copied(),
            None => Some(Cursor::START),
        };
        if known != Some(seen) {
            let entries = None;
            return Ok(Answer {
                device,
                seen,
                entries,
            });
        }
        if is_overtaken || seen != end {
            batch.clear();
        }
        for (op, bytes) in batch {
            if op.content() != bytes.as_deref().map(hash) {
                return Err(format!("server refused {op:?}: wrong bytes"));
            }
            data.tree
                .apply(&op)
                .map_err(|error| format!("server refused {op:?}: {error:?}"))?;
            if let (Some(Content(hash)), Some(bytes)) = (op.content(), bytes) {
                kept.insert(bytes.clone());
                data.chunks.insert(hash, bytes);
            }
            let entry = (device as i64, op);
            end = end.after(&entry);
            data.cursors.push(end);
            data.journal.push(entry);
        }
        Ok(Answer {
            device,
            seen,
            entries: Some(data.journal[len..].to_vec()),
        })
    }

    /// From now on no request of this device has an effect, not even one that is under way.
    pub fn retire(&mut self, device: usize) {
        self.data.latest.insert(device, u64::MAX);
    }

    pub fn has(&self, id: FileId) -> bool {
        self.data.tree.get(id).is_some()
    }

    pub fn place(&self, id: FileId) -> Option<(FileId, String)> {
        let node = self.data.tree.get(id)?;
        Some((node.parent, node.name.clone()))
    }

    /// Everything that ever happened, also what a restored server does not know any more.
    fn ops(&self) -> impl Iterator<Item = &Op> {
        let entries = self.lost.iter().chain(&self.data.journal);
        entries.map(|(_, op)| op)
    }

    /// What happened after the first `seen` entries of the journal, and which device did it.
    pub fn since(&self, seen: usize) -> &[(i64, Op)] {
        &self.data.journal[seen..]
    }

    pub fn had(&self, id: FileId) -> bool {
        self.ops().any(|op| op.id() == id)
    }

    /// Whether anybody ever got `id` under this name.
    pub fn had_name(&self, id: FileId, name: &str) -> bool {
        self.ops().any(|op| match op {
            Op::Create { name: other, .. } | Op::Move { name: other, .. } => {
                op.id() == id && other == name
            }
            _ => false,
        })
    }

    /// The device that was the last one to delete `id`.
    pub fn deleted_by(&self, id: FileId) -> Option<usize> {
        let mut last_first = self.data.journal.iter().rev();
        let entry = last_first.find(|(_, op)| *op == Op::Delete { id });
        entry.map(|(device, _)| *device as usize)
    }

    /// Whether `id` is here, but was deleted before.
    pub fn has_returned(&self, id: FileId) -> bool {
        self.has(id) && self.ops().any(|op| *op == Op::Delete { id })
    }

    pub fn read(&self, content: Content) -> Option<&[u8]> {
        self.data.chunks.get(&content.0).map(Vec::as_slice)
    }

    /// Everything by path. A folder has no bytes.
    pub fn paths(&self) -> BTreeMap<String, Option<&[u8]>> {
        let tree = &self.data.tree;
        let entries = tree.iter().map(|(id, node)| {
            let bytes = match node.kind {
                Kind::File(content) => self.read(content),
                Kind::Folder => None,
            };
            (crate::path(tree, id), bytes)
        });
        entries.collect()
    }
}

pub fn kind(bytes: Option<&[u8]>) -> Kind {
    bytes.map_or(Kind::Folder, |bytes| Kind::File(hash(bytes)))
}

pub fn hash(bytes: &[u8]) -> Content {
    let content = Content(blake3::hash(bytes).into());
    crate::trace::hashed(bytes, content);
    content
}

pub fn show(tree: &Tree) -> String {
    let nodes = tree.iter().map(|(id, node)| {
        let path = crate::path(tree, id);
        format!("{path:?} {id:?} {:?}", node.kind)
    });
    let mut nodes: Vec<_> = nodes.collect();
    nodes.sort();
    nodes.join(", ")
}
