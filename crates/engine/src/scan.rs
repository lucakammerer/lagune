use alloc::collections::BTreeSet;

use crate::{FileId, Rules, Synced, Tree};

/// Decides during a scan of the disk what is not synced.
///
/// What is synced already stays synced, whatever new rules say, as Git does with tracked files.
/// Otherwise it would look deleted.
pub struct Scan<'a> {
    synced: &'a Synced,
    /// Many programs save by replacing a file with a new one, which has another id.
    places: BTreeSet<(FileId, &'a str, bool)>,
}

impl<'a> Scan<'a> {
    pub fn new(synced: &'a Synced, remote: &'a Tree) -> Self {
        let places = synced.places(remote).collect();
        Self { synced, places }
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
            // The rules know the name that the file had, and not the one of its detour.
            let is_saved_on_detour = !is_folder && self.synced.replaced(id, name).is_some();
            rules.is_ignored(name, is_folder)
                && !is_saved_on_detour
                && !self.places.contains(&(parent, name, is_folder))
        })
    }
}
