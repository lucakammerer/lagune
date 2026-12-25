use alloc::{collections::BTreeMap, string::String};

use serde::{Deserialize, Serialize};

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

#[derive(Clone, Debug, PartialEq, Eq)]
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
    /// Empty, `.`, `..`, or containing `/` or NUL.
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

/// Files and folders by id. Every one is reachable from the root and has a unique place.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Tree {
    nodes: BTreeMap<FileId, Node>,
    /// Which node is at a parent and name. Always mirrors `nodes`.
    places: BTreeMap<(FileId, String), FileId>,
}

impl Tree {
    pub fn iter(&self) -> impl Iterator<Item = (FileId, &Node)> {
        self.nodes.iter().map(|(&id, node)| (id, node))
    }

    pub fn get(&self, id: FileId) -> Option<&Node> {
        self.nodes.get(&id)
    }

    /// What is called `name` in `parent`.
    pub(crate) fn at(&self, parent: FileId, name: &str) -> Option<FileId> {
        self.places.get(&(parent, String::from(name))).copied()
    }

    /// What is directly in the folder `id`, by name.
    pub fn children(&self, id: FileId) -> impl Iterator<Item = (FileId, &Node)> {
        let from_first_child = self.places.range((id, String::new())..);
        let children = from_first_child.take_while(move |((parent, _), _)| *parent == id);
        children.filter_map(|(_, &child)| Some((child, self.nodes.get(&child)?)))
    }

    pub(crate) fn first_child(&self, id: FileId) -> Option<FileId> {
        self.children(id).next().map(|(child, _)| child)
    }

    pub fn apply(&mut self, op: &Op) -> Result<(), Error> {
        match op {
            Op::Create {
                id,
                parent,
                name,
                kind,
            } => self.create(*id, *parent, name, *kind),
            Op::Edit { id, content } => self.edit(*id, *content),
            Op::Move { id, parent, name } => self.move_to(*id, *parent, name),
            Op::Delete { id } => self.delete(*id),
        }
    }

    pub(crate) fn create(
        &mut self,
        id: FileId,
        parent: FileId,
        name: &str,
        kind: Kind,
    ) -> Result<(), Error> {
        if id == FileId::ROOT || self.nodes.contains_key(&id) {
            return Err(Error::IdTaken);
        }
        let place = self.free_place(id, parent, name)?;
        let name = place.1.clone();
        self.places.insert(place, id);
        self.nodes.insert(id, Node { parent, name, kind });
        Ok(())
    }

    fn edit(&mut self, id: FileId, content: Content) -> Result<(), Error> {
        match &mut self.nodes.get_mut(&id).ok_or(Error::NotFound)?.kind {
            Kind::File(old) => *old = content,
            Kind::Folder => return Err(Error::NotAFile),
        }
        Ok(())
    }

    fn move_to(&mut self, id: FileId, parent: FileId, name: &str) -> Result<(), Error> {
        if !self.nodes.contains_key(&id) {
            return Err(Error::NotFound);
        }
        let place = self.free_place(id, parent, name)?;
        let mut above = parent;
        while let Some(node) = self.nodes.get(&above) {
            if above == id {
                return Err(Error::MoveIntoItself);
            }
            above = node.parent;
        }
        let node = self.nodes.get_mut(&id).ok_or(Error::NotFound)?;
        let old_name = core::mem::replace(&mut node.name, place.1.clone());
        let old_parent = core::mem::replace(&mut node.parent, parent);
        self.places.remove(&(old_parent, old_name));
        self.places.insert(place, id);
        Ok(())
    }

    fn delete(&mut self, id: FileId) -> Result<(), Error> {
        if !self.nodes.contains_key(&id) {
            return Err(Error::NotFound);
        }
        if self.first_child(id).is_some() {
            return Err(Error::NotEmpty);
        }
        let node = self.nodes.remove(&id).ok_or(Error::NotFound)?;
        self.places.remove(&(node.parent, node.name));
        Ok(())
    }

    /// The place `name` in `parent`, if `id` can be there.
    fn free_place(
        &self,
        id: FileId,
        parent: FileId,
        name: &str,
    ) -> Result<(FileId, String), Error> {
        if matches!(name, "" | "." | "..") || name.contains(['/', '\0']) {
            return Err(Error::InvalidName);
        }
        if parent != FileId::ROOT {
            match self.nodes.get(&parent).ok_or(Error::ParentNotFound)?.kind {
                Kind::Folder => {}
                Kind::File(_) => return Err(Error::ParentNotAFolder),
            }
        }
        let place = (parent, String::from(name));
        match self.places.get(&place) {
            Some(&other) if other != id => Err(Error::NameTaken),
            _ => Ok(place),
        }
    }
}
