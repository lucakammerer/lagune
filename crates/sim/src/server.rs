use std::collections::{BTreeMap, BTreeSet};

use engine::{Content, FileId, Kind, Op, Tree};

/// The server, in memory. It keeps every version of every file.
#[derive(Default)]
pub struct Server {
    tree: Tree,
    files: BTreeMap<FileId, Vec<u8>>,
    history: BTreeSet<Vec<u8>>,
}

impl Server {
    /// `bytes` belong to an operation that has content.
    pub fn apply(&mut self, op: &Op, bytes: Option<&[u8]>) -> Result<(), String> {
        if content(op) != bytes.map(hash) {
            return Err(format!("server refused {op:?}: wrong bytes"));
        }
        self.tree
            .apply(op)
            .map_err(|error| format!("server refused {op:?}: {error:?}"))?;
        let replaced = match (op, bytes) {
            (Op::Create { id, .. } | Op::Edit { id, .. }, Some(bytes)) => {
                self.files.insert(*id, bytes.to_vec())
            }
            (Op::Delete { id }, _) => self.files.remove(id),
            _ => None,
        };
        self.history.extend(replaced);
        Ok(())
    }

    pub fn has(&self, bytes: &Vec<u8>) -> bool {
        self.history.contains(bytes) || self.files.values().any(|file| file == bytes)
    }

    /// Everything by path. A folder has no bytes.
    pub fn paths(&self) -> BTreeMap<String, Option<&[u8]>> {
        let entries = self.tree.iter().map(|(id, node)| {
            let mut path = node.name.clone();
            let mut parent = node.parent;
            while let Some(node) = self.tree.get(parent) {
                path = format!("{}/{path}", node.name);
                parent = node.parent;
            }
            (path, self.files.get(&id).map(Vec::as_slice))
        });
        entries.collect()
    }
}

/// The content the server needs for `op`.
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

pub fn hash(bytes: &[u8]) -> Content {
    Content(blake3::hash(bytes).into())
}
