use std::collections::BTreeMap;

use engine::{Content, FileId, Kind, Op, Tree};

/// The server, in memory. It keeps every version of every file.
#[derive(Default)]
pub struct Server {
    tree: Tree,
    /// Everything that ever happened, in order.
    journal: Vec<Op>,
    chunks: BTreeMap<[u8; 32], Vec<u8>>,
}

impl Server {
    /// What happened since a device knew `seen` entries of the journal.
    pub fn changes_since(&self, seen: usize) -> &[Op] {
        &self.journal[seen..]
    }

    /// Applies all operations of `batch` at once, each with the bytes that belong to its content.
    /// False, without any effect, if the device has not seen the whole journal: it may be about to
    /// undo what it does not know.
    pub fn apply(&mut self, batch: &[(Op, Option<&[u8]>)], seen: usize) -> Result<bool, String> {
        if seen != self.journal.len() {
            return Ok(false);
        }
        for (op, bytes) in batch {
            if content(op) != bytes.map(hash) {
                return Err(format!("server refused {op:?}: wrong bytes"));
            }
            self.tree
                .apply(op)
                .map_err(|error| format!("server refused {op:?}: {error:?}"))?;
            self.journal.push(op.clone());
            if let (Some(Content(hash)), Some(bytes)) = (content(op), bytes) {
                self.chunks.insert(hash, bytes.to_vec());
            }
        }
        Ok(true)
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
