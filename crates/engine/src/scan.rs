use alloc::{collections::BTreeMap, vec::Vec};
use core::cell::{OnceCell, RefCell};

use crate::{FileId, Kind, Node, Rules, Said, Synced, Tree, ignore::is_git_folder};

/// Decides during a scan of the disk what is not synced.
///
/// What is synced already stays synced, whatever new rules say, as Git does with tracked files.
/// Otherwise it would look deleted.
pub struct Scan<'a> {
    synced: &'a Synced,
    remote: &'a Tree,
    /// The places of what is synced, see [`Synced::other_places`], with the id that was there. Few scans
    /// need them.
    places: OnceCell<BTreeMap<(FileId, &'a str, bool), FileId>>,
    /// The same for what is ignored without a rule, see [`Synced::ignored_places`].
    ignored_places: BTreeMap<(FileId, &'a str), Option<Said>>,
    /// Folders that others have deleted. Only what is ignored in them still has its place.
    deleted: OnceCell<BTreeMap<(FileId, &'a str), FileId>>,
    /// The new folders in the place of synced ones, the id of those, and whether they or one above are
    /// deleted. A build deletes its folder and makes it again, for example.
    made_again: RefCell<BTreeMap<FileId, (FileId, bool)>>,
}

impl<'a> Scan<'a> {
    pub fn new(synced: &'a Synced, remote: &'a Tree) -> Self {
        Self {
            synced,
            remote,
            places: OnceCell::new(),
            ignored_places: synced.ignored_places().collect(),
            deleted: OnceCell::new(),
            made_again: RefCell::default(),
        }
    }

    /// Everything in `local`, as it was at the last scan, about which [`Scan::is_ignored`] may say
    /// something else now although it is still in the same place.
    pub fn undecided(&self, local: &Tree) -> Vec<FileId> {
        let mut ids = local.nodes.differences(&self.synced.nodes);
        ids.retain(|&id| local.get(id).is_some() && !self.synced.is_shared(id));
        ids
    }

    /// Something synced that is or was called `name` in `parent`. Many programs save by replacing a file
    /// with a new one, which has another id.
    fn synced_there(&self, parent: FileId, name: &str, is_folder: bool) -> Option<FileId> {
        let place = (parent, name, is_folder);
        let on_server = self.remote.at(parent, name);
        on_server
            .filter(|&id| self.synced.place(id, self.remote) == Some(place))
            .or_else(|| {
                let places = || self.synced.other_places(self.remote).collect();
                self.places.get_or_init(places).get(&place).copied()
            })
    }

    /// Whether `id` is new in the place of something synced, or of something on a detour.
    pub(crate) fn is_replacement(&self, id: FileId, node: &Node) -> bool {
        let is_folder = node.kind == Kind::Folder;
        let old = self.synced_there(node.parent, &node.name, is_folder);
        old.is_some() || !is_folder && self.synced.is_saved_on_detour(id, &node.name)
    }

    /// The same for a folder that others have deleted.
    fn deleted_there(&self, parent: FileId, name: &str) -> Option<FileId> {
        let deleted = || self.synced.deleted_folders(self.remote).collect();
        let deleted = self.deleted.get_or_init(deleted);
        deleted.get(&(parent, name)).copied()
    }

    /// Whether `id`, which is called `name` in `parent`, is not synced. If it is a folder, neither
    /// is anything in it, and the scan must not enter it. `rules` are those of `parent`, and the
    /// scan has to ask about that one first.
    pub fn is_ignored(
        &self,
        rules: &Rules,
        id: FileId,
        parent: FileId,
        name: &str,
        is_folder: bool,
    ) -> bool {
        // Also if it was synced before it got this name.
        if is_git_folder(name) {
            return true;
        }
        if self.synced.is_shared(id) {
            return false;
        }
        let old_parent = self.made_again.borrow().get(&parent).copied();
        let (old_parent, is_deleted) = old_parent.unwrap_or((parent, false));
        let old = self.synced_there(old_parent, name, is_folder);
        if is_folder {
            let old = old.map(|old| (old, is_deleted));
            let deleted = || Some((self.deleted_there(old_parent, name)?, true));
            if let Some(old) = old.or_else(deleted) {
                self.made_again.borrow_mut().insert(id, old);
            }
        }
        let was_synced = old.is_some() && !is_deleted;
        // Its user has changed the rules for it since then, so they decide again.
        let is_allowed = |parent: FileId| {
            let old = self.ignored_places.get(&(parent, name)).copied().flatten();
            let is_more = |(old, said): (Said, Said)| said.allows_more(old, is_folder);
            old.zip(rules.said(name, is_folder)).is_some_and(is_more)
        };
        let exception = self.synced.exception(id, parent, name);
        let exception = exception.filter(|&is_ignored| !(is_ignored && is_allowed(parent)));
        exception.unwrap_or_else(|| {
            // The rules know the name that the file had, and not the one of its detour.
            let is_saved_on_detour = !is_folder && self.synced.is_saved_on_detour(id, name);
            // The last merge may know the new folder already, but not yet that the old one is gone.
            let mut folders = [parent, old_parent].into_iter();
            let is_there = |it: FileId| self.ignored_places.contains_key(&(it, name));
            let stays_ignored = folders.any(|it| is_there(it) && !is_allowed(it)) && !crate::makes(66);
            let mut places = self.ignored_places.keys();
            let stays_ignored = stays_ignored
                || places.any(|(folder, other)| {
                    let is_hidden = *folder != FileId::ROOT && !self.synced.is_shared(*folder);
                    *other == name && (crate::makes(22) || crate::makes(23) && is_hidden)
                });
            !was_synced
                && !is_saved_on_detour
                && (stays_ignored || rules.is_ignored(name, is_folder))
        })
    }
}
