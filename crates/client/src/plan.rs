//! What a sync would do, for its user.

use std::{
    collections::BTreeSet,
    fmt::{self, Display, Formatter},
};

use engine::{FileId, Node, Tree};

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
    /// For both sides how it is, and how it would be. Rules that arrive with the sync may forbid to send
    /// what is `unsure`.
    pub(crate) fn new(
        away: Option<Error>,
        server: (&Tree, &Tree),
        folder: (&Tree, &Tree),
        unsure: &BTreeSet<FileId>,
    ) -> Self {
        Self {
            away,
            server: changes(server, unsure),
            folder: changes(folder, &BTreeSet::new()),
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

/// Everything under the path that it has until then, by path. What moves with its folder is not in it.
fn changes((from, to): (&Tree, &Tree), unsure: &BTreeSet<FileId>) -> Vec<(String, String)> {
    let path = |tree, id| names(tree, id).join("/");
    let place = |node: &Node| (node.parent, node.name.clone());
    let ids: BTreeSet<FileId> = from.iter().chain(to.iter()).map(|(id, _)| id).collect();
    let mut changes = Vec::new();
    for id in ids {
        match (from.get(id), to.get(id)) {
            (None, _) if unsure.contains(&id) => {
                changes.push((path(to, id), "new, unless a rule leaves it out then".into()));
            }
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
