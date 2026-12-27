use alloc::collections::{BTreeMap, BTreeSet};
use core::cell::RefCell;

use crate::{FileId, Rules, Synced, Tree, ignore::is_git_folder};

/// Decides during a scan of the disk what is not synced.
///
/// What is synced already stays synced, whatever new rules say, as Git does with tracked files.
/// Otherwise it would look deleted.
pub struct Scan<'a> {
    synced: &'a Synced,
    /// Many programs save by replacing a file with a new one, which has another id. With the id that
    /// was there.
    places: BTreeMap<(FileId, &'a str, bool), FileId>,
    /// The same for what is ignored without a rule.
    ignored_places: BTreeSet<(FileId, &'a str)>,
    /// Folders that others have deleted. Only what is ignored in them still has its place.
    deleted: BTreeMap<(FileId, &'a str), FileId>,
    /// The new folders in the place of synced ones, the id of those, and whether they or one above are
    /// deleted. A build deletes its folder and makes it again, for example.
    made_again: RefCell<BTreeMap<FileId, (FileId, bool)>>,
}

impl<'a> Scan<'a> {
    pub fn new(synced: &'a Synced, remote: &'a Tree) -> Self {
        Self {
            synced,
            places: synced.places(remote).collect(),
            ignored_places: synced.ignored_places().collect(),
            deleted: synced.deleted_folders(remote).collect(),
            made_again: RefCell::default(),
        }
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
        let old = self.places.get(&(old_parent, name, is_folder));
        if is_folder {
            let old = old.map(|&old| (old, is_deleted));
            let deleted = || Some((*self.deleted.get(&(old_parent, name))?, true));
            if let Some(old) = old.or_else(deleted) {
                self.made_again.borrow_mut().insert(id, old);
            }
        }
        let was_synced = old.is_some() && !is_deleted;
        let exception = self.synced.exception(id, parent, name);
        exception.unwrap_or_else(|| {
            // The rules know the name that the file had, and not the one of its detour.
            let is_saved_on_detour = !is_folder && self.synced.replaced(id, name).is_some();
            // The last merge may know the new folder already, but not yet that the old one is gone.
            let mut folders = [parent, old_parent].into_iter();
            let stays_ignored = folders.any(|it| self.ignored_places.contains(&(it, name)));
            !was_synced
                && !is_saved_on_detour
                && (stays_ignored || rules.is_ignored(name, is_folder))
        })
    }
}
