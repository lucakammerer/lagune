use alloc::{string::String, vec::Vec};
use core::iter;

use serde::{Deserialize, Serialize};

use crate::Map;

/// Identifies a file or folder for its whole life, whatever its name or place. The caller
/// chooses it, because the engine has no source of randomness.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct FileId(pub u128);

impl FileId {
    /// The synced folder itself. It always exists and is not a [`Node`].
    pub const ROOT: Self = Self(0);
}

/// BLAKE3 hash of a file's bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Content(pub [u8; 32]);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Kind {
    Folder,
    File(Content),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Node {
    pub parent: FileId,
    pub name: String,
    pub kind: Kind,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Op {
    Create {
        id: FileId,
        parent: FileId,
        name: String,
        kind: Kind,
    },
    Edit {
        id: FileId,
        content: Content,
    },
    /// Moves, renames or both. A folder takes everything below it along.
    Move {
        id: FileId,
        parent: FileId,
        name: String,
    },
    /// Deletes a file or an empty folder. A folder's content has to be deleted first, so that
    /// nothing disappears without being named.
    Delete {
        id: FileId,
    },
}

impl Op {
    /// The file or folder that it is about.
    pub fn id(&self) -> FileId {
        match self {
            Self::Create { id, .. }
            | Self::Edit { id, .. }
            | Self::Move { id, .. }
            | Self::Delete { id } => *id,
        }
    }

    /// The content that it gives a file.
    pub fn content(&self) -> Option<Content> {
        match self {
            Self::Create {
                kind: Kind::File(content),
                ..
            }
            | Self::Edit { content, .. } => Some(*content),
            _ => None,
        }
    }
}

/// Why an operation was refused. The tree is then unchanged.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Error {
    /// No such file or folder, or it is the root, which cannot be changed.
    NotFound,
    IdTaken,
    /// Empty, `.`, `..`, or containing `/` or NUL. For the server also what is never synced.
    InvalidName,
    /// The parent already has a child with exactly this name.
    NameTaken,
    ParentNotFound,
    ParentNotAFolder,
    NotAFile,
    NotEmpty,
    /// A folder cannot move into itself or anything below it.
    MoveIntoItself,
}

/// Files and folders by id. Every one is reachable from the root and has a unique place. A clone costs
/// nothing, see [`Map`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Tree {
    pub(crate) nodes: Map<FileId, Node>,
    /// Which node is at a parent and name. Always mirrors `nodes`.
    places: Map<(FileId, String), FileId>,
}

impl Tree {
    pub fn iter(&self) -> impl Iterator<Item = (FileId, &Node)> {
        self.nodes.iter().map(|(&id, node)| (id, node))
    }

    pub fn get(&self, id: FileId) -> Option<&Node> {
        self.nodes.get(&id)
    }

    /// Everything that is only in one of the two or not the same in both, by id.
    pub fn differences(&self, other: &Self) -> Vec<FileId> {
        self.nodes.differences(&other.nodes)
    }

    /// What is called `name` in `parent`.
    pub fn at(&self, parent: FileId, name: &str) -> Option<FileId> {
        self.places.get(&(parent, String::from(name))).copied()
    }

    /// What is directly in the folder `id`, by name.
    pub fn children(&self, id: FileId) -> impl Iterator<Item = (FileId, &Node)> {
        let from_first_child = self.places.iter_from(&(id, String::new()));
        let children = from_first_child.take_while(move |((parent, _), _)| *parent == id);
        children.filter_map(|(_, &child)| Some((child, self.nodes.get(&child)?)))
    }

    pub(crate) fn first_child(&self, id: FileId) -> Option<FileId> {
        self.children(id).next().map(|(child, _)| child)
    }

    /// Whether [`Tree::apply`] would do that.
    pub fn check(&self, op: &Op) -> Result<(), Error> {
        let get = |id| self.nodes.get(id).ok_or(Error::NotFound);
        match op {
            Op::Create {
                id, parent, name, ..
            } => {
                if *id == FileId::ROOT || self.nodes.contains_key(id) {
                    return Err(Error::IdTaken);
                }
                self.check_place(*id, *parent, name)
            }
            Op::Edit { id, .. } => match get(id)?.kind {
                Kind::File(_) => Ok(()),
                Kind::Folder => Err(Error::NotAFile),
            },
            Op::Move { id, parent, name } => {
                get(id)?;
                self.check_place(*id, *parent, name)?;
                let above = |above: &FileId| Some(self.nodes.get(above)?.parent);
                match iter::successors(Some(*parent), above).any(|above| above == *id) {
                    true => Err(Error::MoveIntoItself),
                    false => Ok(()),
                }
            }
            Op::Delete { id } => {
                get(id)?;
                match self.first_child(*id) {
                    Some(_) => Err(Error::NotEmpty),
                    None => Ok(()),
                }
            }
        }
    }

    pub fn apply(&mut self, op: &Op) -> Result<(), Error> {
        self.check(op)?;
        match op.clone() {
            Op::Create {
                id,
                parent,
                name,
                kind,
            } => self.put(id, Node { parent, name, kind }),
            Op::Edit { id, content } => {
                let node = self.nodes.get_mut(&id).ok_or(Error::NotFound)?;
                node.kind = Kind::File(content);
            }
            Op::Move { id, parent, name } => {
                let kind = self.take(id).ok_or(Error::NotFound)?.kind;
                self.put(id, Node { parent, name, kind });
            }
            Op::Delete { id } => _ = self.take(id),
        }
        Ok(())
    }

    /// Takes `id` out, whatever is in it. That is not reachable any more until `id` is created again.
    pub fn take(&mut self, id: FileId) -> Option<Node> {
        let node = self.nodes.remove(&id)?;
        self.places.remove(&(node.parent, node.name.clone()));
        Some(node)
    }

    /// The place has to be free.
    pub(crate) fn put(&mut self, id: FileId, node: Node) {
        self.places.insert((node.parent, node.name.clone()), id);
        self.nodes.insert(id, node);
    }

    pub(crate) fn create(
        &mut self,
        id: FileId,
        parent: FileId,
        name: &str,
        kind: Kind,
    ) -> Result<(), Error> {
        let name = name.into();
        self.apply(&Op::Create {
            id,
            parent,
            name,
            kind,
        })
    }

    /// Whether `id` can be called `name` in `parent`.
    fn check_place(&self, id: FileId, parent: FileId, name: &str) -> Result<(), Error> {
        if matches!(name, "" | "." | "..") || name.contains(['/', '\0']) {
            return Err(Error::InvalidName);
        }
        if parent != FileId::ROOT {
            match self.nodes.get(&parent).ok_or(Error::ParentNotFound)?.kind {
                Kind::Folder => {}
                Kind::File(_) => return Err(Error::ParentNotAFolder),
            }
        }
        match self.at(parent, name) {
            Some(other) if other != id => Err(Error::NameTaken),
            _ => Ok(()),
        }
    }
}
