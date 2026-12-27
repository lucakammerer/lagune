use alloc::{collections::BTreeSet, vec::Vec};
use core::cell::OnceCell;

use crate::{FileId, Rules, Synced, Tree};

/// Decides during a scan of the disk what is not synced.
///
/// What is synced already stays synced, whatever new rules say, as Git does with tracked files.
/// Otherwise it would look deleted.
pub struct Scan<'a> {
    synced: &'a Synced,
    remote: &'a Tree,
    /// The places of what is synced, see [`Synced::other_places`]. Few scans need them.
    places: OnceCell<BTreeSet<(FileId, &'a str, bool)>>,
}

impl<'a> Scan<'a> {
    pub fn new(synced: &'a Synced, remote: &'a Tree) -> Self {
        Self {
            synced,
            remote,
            places: OnceCell::new(),
        }
    }

    /// Everything in `local`, as it was at the last scan, about which [`Scan::is_ignored`] may say
    /// something else now although it is still in the same place.
    pub fn undecided(&self, local: &Tree) -> Vec<FileId> {
        let mut ids = local.nodes.differences(&self.synced.nodes);
        ids.retain(|&id| local.get(id).is_some() && !self.synced.is_shared(id));
        ids
    }

    /// Whether something synced is or was called `name` in `parent`. Many programs save by replacing a
    /// file with a new one, which has another id.
    fn is_synced_place(&self, parent: FileId, name: &str, is_folder: bool) -> bool {
        let place = (parent, name, is_folder);
        let on_server = self.remote.at(parent, name);
        on_server.is_some_and(|id| self.synced.place(id, self.remote) == Some(place))
            || (self.places)
                .get_or_init(|| self.synced.other_places(self.remote).collect())
                .contains(&place)
    }

    /// Whether `id`, which is called `name` in `parent`, is not synced. If it is a folder, neither
    /// is anything in it, and the scan must not enter it. `rules` are those of `parent`.
    pub fn is_ignored(
        &self,
        rules: &Rules,
        id: FileId,
        parent: FileId,
        name: &str,
        is_folder: bool,
    ) -> bool {
        // Also if it was synced before it got this name.
        if name == ".git" {
            return true;
        }
        if self.synced.is_shared(id) {
            return false;
        }
        let exception = self.synced.exception(id, parent, name);
        exception.unwrap_or_else(|| {
            rules.is_ignored(name, is_folder) && !self.is_synced_place(parent, name, is_folder)
        })
    }
}
