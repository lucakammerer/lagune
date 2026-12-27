//! What a sync would do, for its user.

use std::{
    collections::BTreeSet,
    fmt::{self, Display, Formatter},
};

use engine::{FileId, Node, Op, Tree};

use crate::{Error, folder::names};

/// From [`Device::plan_only`](crate::Device::plan_only).
pub struct Plan {
    /// Why the server did not answer. Then nothing can happen before it does.
    away: Option<Error>,
    /// Paths, each with what happens to it.
    server: Vec<(String, String)>,
    folder: Vec<(String, String)>,
}

impl Plan {
    /// For both sides how it is, and how it would be.
    pub(crate) fn new(away: Option<Error>, server: (&Tree, &Tree), folder: (&Tree, &Tree)) -> Self {
        Self {
            away,
            server: changes(server),
            folder: changes(folder),
        }
    }
}

impl Display for Plan {
    fn fmt(&self, f: &mut Formatter) -> fmt::Result {
        if let Some(error) = &self.away {
            writeln!(
                f,
                "There is {error}. All of this waits for it, and nobody knows what others did:"
            )?;
        }
        if self.server.is_empty() && self.folder.is_empty() {
            return writeln!(f, "Nothing is left to be done.");
        }
        for (place, changes) in [
            ("On the server", &self.server),
            ("In the folder", &self.folder),
        ] {
            if !changes.is_empty() {
                writeln!(f, "{place}:")?;
            }
            for (path, change) in changes {
                writeln!(f, "  {path:?}: {change}")?;
            }
        }
        Ok(())
    }
}

/// What the operations of a plan lead to.
pub(crate) fn after<'a>(tree: &Tree, ops: impl IntoIterator<Item = &'a Op>) -> Tree {
    let mut tree = tree.clone();
    for op in ops {
        tree.apply(op).expect("a plan is possible");
    }
    tree
}

/// Everything under the path that it has until then, by path. What moves with its folder is not in it.
fn changes((from, to): (&Tree, &Tree)) -> Vec<(String, String)> {
    let path = |tree, id| names(tree, id).join("/");
    let place = |node: &Node| (node.parent, node.name.clone());
    let ids: BTreeSet<FileId> = from.iter().chain(to.iter()).map(|(id, _)| id).collect();
    let mut changes = Vec::new();
    for id in ids {
        match (from.get(id), to.get(id)) {
            (None, _) => changes.push((path(to, id), "new".into())),
            (_, None) => changes.push((path(from, id), "is deleted".into())),
            (Some(old), Some(new)) => {
                if old.kind != new.kind {
                    changes.push((path(from, id), "new version".into()));
                }
                if place(old) != place(new) {
                    changes.push((path(from, id), format!("moves to {:?}", path(to, id))));
                }
            }
        }
    }
    changes.sort_unstable();
    changes
}
