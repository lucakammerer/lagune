use alloc::{collections::BTreeSet, string::String, vec::Vec};
use core::iter;

use serde::{Deserialize, Serialize};

use crate::{Map, map::hash};

/// Identifies a file or folder for its whole life, whatever its name or place. The caller
/// chooses it, because the engine has no source of randomness.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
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
    /// Which nodes are in a parent. Always mirrors `nodes`, which has the names, because they would need
    /// too much memory here.
    places: Map<(FileId, NameKey, FileId), ()>,
}

/// The first bytes of a name and the hash of all of it. Finds the name and sorts it, but others can have
/// the same.
type NameKey = ([u8; 8], u64);

fn name_key(name: &str) -> NameKey {
    let mut first = [0; 8];
    iter::zip(&mut first, name.bytes()).for_each(|(to, byte)| *to = byte);
    (first, hash(name))
}

fn place_key(id: FileId, node: &Node) -> (FileId, NameKey, FileId) {
    (node.parent, name_key(&node.name), id)
}

fn is_name(name: &str) -> bool {
    !matches!(name, "" | "." | "..") && !name.contains(['/', '\0'])
}

impl Tree {
    /// All of `nodes`, which is much faster than one [`Op::Create`] after the other. `None` if they are no
    /// tree.
    pub fn new(nodes: Map<FileId, Node>) -> Option<Self> {
        // Sorted, so that no entry of the map has to make room for another one.
        let keys = nodes.iter().map(|(&id, node)| place_key(id, node));
        let mut keys: Vec<_> = keys.collect();
        keys.sort_unstable();
        if nodes.contains_key(&FileId::ROOT) || !nodes.iter().all(|(_, node)| is_name(&node.name)) {
            return None;
        }
        let is_unique = |same: &[(FileId, NameKey, FileId)]| {
            let names = same.iter().filter_map(|(_, _, id)| nodes.get(id));
            let names: BTreeSet<_> = names.map(|node| &node.name).collect();
            names.len() == same.len()
        };
        let mut same = keys.chunk_by(|a, b| (a.0, a.1) == (b.0, b.1));
        if !same.all(|same| same.len() == 1 || is_unique(same)) {
            return None;
        }
        let children = keys.chunk_by(|a, b| a.0 == b.0);
        let parents: Vec<_> = children.map(|children| children[0].0).collect();
        let mut reachable = BTreeSet::from([FileId::ROOT]);
        for &parent in &parents {
            let mut way = Vec::new();
            let mut above = parent;
            while !reachable.contains(&above) {
                let node = nodes.get(&above)?;
                // On a longer way, one of them is there twice.
                if node.kind != Kind::Folder || way.len() == parents.len() {
                    return None;
                }
                way.push(above);
                above = node.parent;
            }
            reachable.extend(way);
        }
        let mut places = Map::default();
        keys.into_iter().for_each(|key| places.insert(key, ()));
        Some(Self { nodes, places })
    }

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

    /// See [`Map::share`].
    pub fn share(&mut self, other: &Self) {
        self.nodes.share(&other.nodes);
        self.places.share(&other.places);
    }

    /// What is called `name` in `parent`.
    pub fn at(&self, parent: FileId, name: &str) -> Option<FileId> {
        let key = name_key(name);
        let from_first = self.places.iter_from(&(parent, key, FileId(0)));
        let mut ids = from_first
            .take_while(|((other, other_key, _), ())| (*other, *other_key) == (parent, key))
            .map(|((_, _, id), ())| *id);
        ids.find(|id| self.nodes.get(id).is_some_and(|node| node.name == name))
    }

    /// What is directly in the folder `id`. Sorted by the first bytes of the name.
    pub fn children(&self, id: FileId) -> impl Iterator<Item = (FileId, &Node)> {
        let from_first_child = self.places.iter_from(&(id, ([0; 8], 0), FileId(0)));
        let children = from_first_child.take_while(move |((parent, ..), ())| *parent == id);
        children.filter_map(|((_, _, child), ())| Some((*child, self.nodes.get(child)?)))
    }

    /// The names on the way from the root to `id`.
    pub fn names(&self, id: FileId) -> Vec<&str> {
        let nodes = iter::successors(self.get(id), |node| self.get(node.parent));
        let mut names: Vec<_> = nodes.map(|node| &*node.name).collect();
        names.reverse();
        names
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
        self.places.remove(&place_key(id, &node));
        Some(node)
    }

    /// The place has to be free.
    pub(crate) fn put(&mut self, id: FileId, node: Node) {
        self.places.insert(place_key(id, &node), ());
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
        if !is_name(name) {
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
