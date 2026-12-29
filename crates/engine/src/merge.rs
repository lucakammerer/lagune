use alloc::{
    collections::{BTreeMap, BTreeSet},
    format,
    string::String,
    vec,
    vec::Vec,
};
use core::iter;

use serde::{Deserialize, Serialize};

use crate::{
    Content, FileId, Kind, Map, Node, Op, RULE_FILES, Said, Tree,
    foreign::{Repositories, without_foreign},
    ignore::Counts,
    plan::{detour_id, is_detour},
    scan::Scan,
};

/// What this device and the server last agreed on, for every file and folder on its own.
///
/// While both sides are only partly synced, this does not have to be a [`Tree`]: if each side
/// moved another folder, both old and new places can be in here, even as a circle.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Synced {
    pub(crate) nodes: Map<FileId, Node>,
    /// The name from before of everything that is on a detour on the disk. It is still needed when
    /// `nodes` has forgotten the file, because the other side deleted it.
    names: BTreeMap<FileId, String>,
    /// The old place of everything whose local move was undone. Until it is where the remote side has
    /// it, `nodes` has the local place instead. `None` if it is new on both sides, but not in the same
    /// place, so there is no old one.
    undone: BTreeMap<FileId, OldPlace>,
    /// What this device took out of its old place, or may have, see [`Synced::restarted`], and what is
    /// not in its new one yet. Whatever has the old place now is no new version of it.
    left: BTreeSet<FileId>,
    /// The new name of every deleted folder that has to stay but was in the way. That is no move by
    /// the user, which would bring it back.
    new_names: BTreeMap<FileId, String>,
    /// What the rules do not decide about. Also has places that no file here is known to be in, see
    /// [`Synced::keep_hidden_places`].
    exceptions: BTreeMap<FileId, Exception>,
    /// The same for what [`merge`] wants to get out of the way, and for copies. As long as it is not
    /// there, the old place still counts.
    asides: BTreeMap<FileId, Exception>,
    /// What [`merge`] wants to create on the local side. If the device is killed before that is
    /// recorded, it is known that the server has it too.
    expected: BTreeSet<FileId>,
}

/// How many bytes a name may have on Linux. Other systems count characters, which are never more.
const MAX_NAME: usize = 255;

/// The last half of an id that is no file, but a place in an ignored folder, see
/// [`Synced::keep_hidden_places`]. All others are random, so none of them ends like that.
const PLACE: u64 = 0x5f70_6c61_6365_5f5f;

type OldPlace = Option<(FileId, String)>;

/// Everything in [`Synced`] about one file or folder, to store it. See [`Synced::record`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record {
    node: Option<Node>,
    name: Option<String>,
    undone: Option<OldPlace>,
    has_left: bool,
    new_name: Option<String>,
    exception: Option<Exception>,
    aside: Option<Exception>,
    is_expected: bool,
}

/// Something that is ignored or not, whatever the rules say, until its user moves it.
///
/// Ignored is what had to get out of the way of a synced file, because its new name may match no
/// rule, and what the rules here do not leave out any more because another device changed something.
/// Not ignored is what a conflict keeps.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Exception {
    parent: FileId,
    name: String,
    is_ignored: bool,
    /// What another device changed, if that is the reason: files with rules, and folders that moved. One
    /// without a name stands for all that was there before `said`.
    changed: Vec<RuleFile>,
    /// What the rules said last, see [`Exception::said`].
    said: Vec<RuleFile>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct RuleFile {
    id: FileId,
    parent: FileId,
    /// Empty in [`Exception::changed`] unless it was deleted.
    name: String,
}

impl Exception {
    fn new(parent: FileId, name: &str, is_ignored: bool) -> Self {
        Self {
            parent,
            name: name.into(),
            is_ignored,
            changed: Vec::new(),
            said: Vec::new(),
        }
    }

    /// What the rules here said about it at the last merge. If they allow more now, its user did that.
    /// `None` as long as something from another device is on its way, because then nobody can tell.
    ///
    /// Stored as a file without a name, because versions 0.1.0 and 0.1.1 had files with rules there.
    fn said(&self) -> Option<Said> {
        let [RuleFile { id, name, .. }] = &self.said[..] else {
            return None;
        };
        let counts = |bits: u128| Counts {
            against: (bits >> 32) as u32,
            in_favour: bits as u32,
        };
        name.is_empty().then_some(Said {
            file: counts(id.0 >> 64),
            folder: counts(id.0),
        })
    }

    fn set_said(&mut self, said: Said) {
        let without_name = |id| RuleFile {
            id: FileId(id),
            parent: FileId::ROOT,
            name: String::new(),
        };
        let bits = |it: Counts| u128::from(it.against) << 32 | u128::from(it.in_favour);
        self.said = vec![without_name(bits(said.file) << 64 | bits(said.folder))];
        self.changed = vec![without_name(0)];
    }
}

impl Synced {
    /// What has to be stored about `id`, after [`Synced::apply`] for example. `None` if nothing is
    /// known about it any more.
    pub fn record(&self, id: FileId) -> Option<Record> {
        let record = Record {
            node: self.nodes.get(&id).cloned(),
            name: self.names.get(&id).cloned(),
            undone: self.undone.get(&id).cloned(),
            has_left: self.left.contains(&id),
            new_name: self.new_names.get(&id).cloned(),
            exception: self.exceptions.get(&id).cloned(),
            aside: self.asides.get(&id).cloned(),
            is_expected: self.expected.contains(&id),
        };
        (record != Record::NOTHING).then_some(record)
    }

    /// Adds what was stored about `id`.
    pub fn load(&mut self, id: FileId, record: Record) {
        if let Some(node) = record.node {
            self.nodes.insert(id, node);
        }
        self.names.extend(record.name.map(|it| (id, it)));
        self.undone.extend(record.undone.map(|it| (id, it)));
        self.left.extend(record.has_left.then_some(id));
        self.new_names.extend(record.new_name.map(|it| (id, it)));
        self.exceptions.extend(record.exception.map(|it| (id, it)));
        self.asides.extend(record.aside.map(|it| (id, it)));
        self.expected.extend(record.is_expected.then_some(id));
    }

    /// Needs no memory of its own for what is the same in `tree`, see [`Map::share`].
    pub fn share(&mut self, tree: &Tree) {
        self.nodes.share(&tree.nodes);
    }

    /// Everything whose record is another one than in `old`, after [`merge`] for example.
    pub fn changes_since(&self, old: &Self) -> BTreeSet<FileId> {
        fn add<T: PartialEq>(
            ids: &mut BTreeSet<FileId>,
            old: &BTreeMap<FileId, T>,
            new: &BTreeMap<FileId, T>,
        ) {
            let changed = new.iter().filter(|(id, new)| old.get(id) != Some(new));
            ids.extend(changed.map(|(id, _)| id));
            ids.extend(old.keys().filter(|id| !new.contains_key(id)));
        }
        // So that nobody forgets a new field here.
        let Self {
            nodes,
            names,
            undone,
            left,
            new_names,
            exceptions,
            asides,
            expected,
        } = self;
        let mut ids = left ^ &old.left;
        ids.append(&mut (expected ^ &old.expected));
        ids.extend(nodes.differences(&old.nodes));
        add(&mut ids, &old.names, names);
        add(&mut ids, &old.undone, undone);
        add(&mut ids, &old.new_names, new_names);
        add(&mut ids, &old.exceptions, exceptions);
        add(&mut ids, &old.asides, asides);
        ids
    }

    pub fn get(&self, id: FileId) -> Option<&Node> {
        self.nodes.get(&id)
    }

    /// Whether the server has `id` too. That it has something with this id is not enough: the local
    /// one may be ignored since the server deleted it, and then another device brought it back.
    pub(crate) fn is_shared(&self, id: FileId) -> bool {
        self.nodes.contains_key(&id) || self.expected.contains(&id)
    }

    /// The file on a detour that `id` was saved instead of, if it is new and called `name`. The old
    /// one can still be there with another name, as a backup.
    pub(crate) fn replaced(&self, id: FileId, name: &str) -> Option<FileId> {
        let old = detour_id(name)?;
        let is_on_detour =
            self.left.contains(&old) || [id, old].iter().any(|id| self.names.contains_key(id));
        (old != id && self.get(id).is_none() && is_on_detour).then_some(old)
    }

    /// The same, if no rule applies to `id` because of that. They do if its user took it out of the sync on a
    /// detour, see [`Synced::separate`].
    pub(crate) fn is_saved_on_detour(&self, id: FileId, name: &str) -> bool {
        self.replaced(id, name).is_some() && !self.left.contains(&id)
    }

    /// Whether the server has rules for what `op` creates there that this device does not have yet, or
    /// a folder above in another place, where other rules match. The same goes for the folders in which
    /// it is on this device, if its user has moved one of them. Then it must not be sent before,
    /// because they may forbid it, and nobody can take it back. After that, a new scan is needed.
    ///
    /// If other rules have that place here and are `held`, only those count until they make room. The same
    /// goes for the rules and the places in a repository that is here, see [`Repositories`].
    pub fn waits_for_rules(&self, op: &Op, remote: &Tree, local: &Tree, held: &Held) -> bool {
        let Op::Create {
            id, parent, name, ..
        } = op
        else {
            return false;
        };
        let is_missing = |folder: FileId, name: &str| {
            let own = local.at(folder, name);
            let own = own.filter(|id| held.names.contains(id));
            if own.is_some_and(|id| !local.get(id).is_some_and(is_folder)) {
                return false;
            }
            let is_kept_out = |id: &FileId| held.repositories.keep_out(*id, remote, local);
            let rules = remote.at(folder, name).filter(|id| !is_kept_out(id));
            let rules = rules.and_then(|id| Some((id, remote.get(id)?)));
            rules.is_some_and(|(id, node)| {
                // If it is neither here nor on a detour, this device is about to take it away there too.
                // So no download brings it back, also if a restore of the server did.
                let is_on_detour = local.get(id).is_some_and(|node| is_detour(id, &node.name));
                !is_folder(node) && (self.get(id) != Some(node) || is_on_detour)
            })
        };
        // Also on a detour. Only downloads end that, so nothing waits for an upload here.
        let is_elsewhere = |folder: FileId| {
            let places = remote.get(folder).zip(self.get(folder));
            let has_moved =
                places.is_some_and(|(new, old)| (new.parent, &new.name) != (old.parent, &old.name));
            let node = local.get(folder);
            has_moved && !held.repositories.keep_out(folder, remote, local)
                || node.is_some_and(|node| is_detour(folder, &node.name))
        };
        let above = |&id: &FileId| Some(remote.get(id).or(local.get(id))?.parent);
        let folders = iter::successors(Some(*parent), above);
        // Its user can have moved a folder above to where others have just made rules. Whether that or
        // `op` is sent first depends on the ids.
        let above_here = |&id: &FileId| Some(local.get(id)?.parent);
        let mut folders = folders.chain(iter::successors(Some(*parent), above_here));
        // What replaced something synced, and what a conflict keeps, is sent whatever they say.
        self.exception(*id, *parent, name) != Some(false)
            && folders.any(|folder| {
                is_elsewhere(folder) || RULE_FILES.iter().any(|name| is_missing(folder, name))
            })
    }

    /// Whether `id` in this place is ignored, if the rules do not decide that.
    pub(crate) fn exception(&self, id: FileId, parent: FileId, name: &str) -> Option<bool> {
        if crate::makes(21) && self.exceptions.get(&id).is_some_and(|it| it.is_ignored) {
            return Some(true);
        }
        // On a detour, it still has the place from before.
        let old_name = self.names.get(&id).filter(|_| is_detour(id, name));
        let mut exceptions = [&self.asides, &self.exceptions].into_iter();
        exceptions.find_map(|exceptions| {
            let exception = exceptions.get(&id)?;
            let is_name = exception.name == name || Some(&exception.name) == old_name;
            (exception.parent == parent && is_name).then_some(exception.is_ignored)
        })
    }

    /// The places of what is synced, whether it is a folder, and its id, if it can be in another one on
    /// the server.
    pub(crate) fn other_places(
        &self,
        remote: &Tree,
    ) -> impl Iterator<Item = ((FileId, &str, bool), FileId)> {
        let ids = self.nodes.differences(&remote.nodes).into_iter();
        let ids = ids.chain(self.undone.keys().copied());
        ids.filter_map(|id| Some((self.place(id, remote)?, id)))
    }

    /// The places of everything that is ignored, whatever the rules say, with what they said if its
    /// user can change that. What takes one is no new file either.
    pub(crate) fn ignored_places(&self) -> impl Iterator<Item = ((FileId, &str), Option<Said>)> {
        let exceptions = self.exceptions.values().chain(self.asides.values());
        let ignored = exceptions.filter(|it| it.is_ignored);
        ignored.map(|it| ((it.parent, &*it.name), it.said()))
    }

    /// Where `id` was synced last, and whether it is a folder. What takes its place is no new file,
    /// because many programs save like that. A deleted folder has no place any more. It may only be
    /// on the disk because of what is ignored in it.
    pub(crate) fn place(&self, id: FileId, remote: &Tree) -> Option<(FileId, &str, bool)> {
        let node = self.get(id)?;
        if self.left.contains(&id) || is_folder(node) && remote.get(id).is_none() {
            return None;
        }
        self.last_place(id)
    }

    /// The same, but also if that does not count any more for what is synced.
    fn last_place(&self, id: FileId) -> Option<(FileId, &str, bool)> {
        let node = self.get(id)?;
        let (parent, name) = match self.undone.get(&id) {
            Some(old) => old.as_ref().map(|(parent, name)| (*parent, name))?,
            None => (node.parent, &node.name),
        };
        Some((parent, name, is_folder(node)))
    }

    /// The last places of the folders that the server has deleted. They may only be on the disk because
    /// of what is ignored in them.
    pub(crate) fn deleted_folders(
        &self,
        remote: &Tree,
    ) -> impl Iterator<Item = ((FileId, &str), FileId)> {
        let ids = self.nodes.differences(&remote.nodes).into_iter();
        let deleted = ids.filter(|&id| remote.get(id).is_none());
        deleted.filter_map(|id| {
            let (parent, name, is_folder) = self.last_place(id)?;
            is_folder.then_some(((parent, name), id))
        })
    }

    /// Records that a folder on the local side has another id now, see [`Aside`]. Otherwise what is
    /// in it would look moved.
    pub fn change_id(&mut self, old: FileId, new: FileId) {
        let nodes = self.nodes.iter();
        let children = nodes.filter_map(|(&id, node)| (node.parent == old).then_some(id));
        for id in children.collect::<Vec<_>>() {
            if let Some(node) = self.nodes.get_mut(&id) {
                node.parent = new;
            }
        }
        let old_parents = self.undone.values_mut().flatten().map(|(parent, _)| parent);
        for parent in old_parents {
            if *parent == old {
                *parent = new;
            }
        }
        self.move_exceptions(old, new);
    }

    /// What is ignored or synced against the rules in the folder `old` is in `new` now.
    fn move_exceptions(&mut self, old: FileId, new: FileId) {
        let exceptions = self.exceptions.values_mut().chain(self.asides.values_mut());
        let parents = exceptions.flat_map(|exception| {
            let parents = exception.changed.iter_mut().map(|file| &mut file.parent);
            parents.chain([&mut exception.parent])
        });
        for parent in parents.filter(|parent| **parent == old) {
            *parent = new;
        }
    }

    /// Records that something on the local side has the id `new` now, because `old` is something else
    /// on the server, see [`merge`]. If it is ignored without a rule, it stays so, and so does what is
    /// in it.
    pub fn separate(&mut self, old: FileId, new: FileId) {
        self.move_exceptions(old, new);
        if crate::makes(24)
            && let Some(node) = self.nodes.get(&old)
        {
            let exception = Exception::new(node.parent, &node.name, true);
            self.exceptions.insert(new, exception);
        }
        let left = self.get(old).filter(|_| self.left.contains(&old));
        let name = self.names.get(&old).or(left.map(|node| &node.name));
        if let Some(name) = name.cloned() {
            self.names.insert(new, name);
            self.left.insert(new);
        }
        for exceptions in [&mut self.exceptions, &mut self.asides] {
            // The others are about what comes back or is about to be created.
            if exceptions.get(&old).is_some_and(|it| it.is_ignored)
                && let Some(exception) = exceptions.remove(&old)
                && !crate::makes(64)
            {
                exceptions.insert(new, exception);
            }
        }
    }

    /// Another device has just created `id` in `remote`. Whether something else on this disk has that id,
    /// and needs a new one, see [`Synced::separate`]. When its user took it out of the sync, that deleted
    /// it for the others, and since then it is another file. It may be where only new rules in `remote`
    /// forbid it, so [`merge`] must not take it for a new version. `local` and `ignored` are from the last
    /// scan.
    ///
    /// Not if both are alike, or if a conflict keeps it here: two devices can have made the same copy. But
    /// what `remote` does not have was deleted there, also if it is in the place of something synced by now. A
    /// restored server has it back, and will hear of that deletion again.
    pub fn is_another(
        &self,
        id: FileId,
        remote: &Tree,
        local: &Tree,
        ignored: &BTreeSet<FileId>,
    ) -> bool {
        let node = local.get(id).filter(|_| !ignored.contains(&id));
        let is_same = node.zip(remote.get(id)).is_some_and(|(node, other)| {
            let is_kept = self.exception(id, node.parent, &node.name) == Some(false);
            is_kept || other == node
        });
        let is_kept = node
            .is_some_and(|node| self.exception(id, node.parent, &node.name) == Some(false));
        !self.is_shared(id) && !is_same && !(crate::makes(32) && is_kept)
    }

    /// What [`merge`] has forgotten since `old` and is not to be seen here. If its user has only taken it out of
    /// the sync, it needs a new id, see [`Synced::separate`]. When it comes back, it is something new: another
    /// device may only know that the old one was deleted, and after a restore of the server it says so again.
    pub fn forgotten_since(
        &self,
        old: &Self,
        local: &Tree,
        ignored: &BTreeSet<FileId>,
    ) -> Vec<FileId> {
        let mut ids = old.nodes.differences(&self.nodes);
        ids.retain(|id| {
            let is_here = local.get(*id).is_some() && !ignored.contains(id);
            self.get(*id).is_none() && !is_here
        });
        ids
    }

    /// Notes where everything is now, as [`merge`] does, but plans nothing. This is for a [`merge`] that does not
    /// count because of [`Synced::forgotten_since`]: with the new ids, nobody can tell any more what has the place
    /// of something that stays ignored.
    pub fn note_local(&mut self, remote: &Tree, local: &Tree, ignored: &BTreeSet<FileId>) {
        let different = remote.differences(local);
        let local = Local::new(self, local, ignored, &different);
        self.note_places(&local);
    }

    fn note_places(&mut self, local: &Local) {
        self.note_new_names(local);
        self.restore_old_places(local);
        self.update_exceptions(local);
    }

    /// The device was killed, and `local` is what the first scan after that found. If another device
    /// moved or deleted something and it has left its old place here too, this device may have done
    /// that without recording it. So what has the old place now is no new version of it, and a new scan
    /// is needed after the next [`merge`].
    pub fn restarted(&mut self, remote: &Tree, local: &Tree) {
        let place = |node: &Node| (node.parent, node.name.clone());
        for (&id, node) in self.nodes.iter() {
            let old = match self.undone.get(&id) {
                Some(old) => old.clone(),
                None => Some(place(node)),
            };
            let has_left = remote.get(id).is_none_or(|node| Some(place(node)) != old);
            if has_left && local.get(id).map(place) != Some(place(node)) {
                self.left.insert(id);
            }
        }
    }

    /// The remote side has lost its last changes. `remote` is how it was with them, `common` without
    /// them, and `journal` is everything that led to `common`. From now on, those that arrived on the
    /// local side count as changes by its user, so [`merge`] sends them again.
    ///
    /// Whatever has an id from `common` and [`Synced::is_another`] needs a new one before, see
    /// [`Synced::separate`]. `local` and `ignored` are from a scan after that. Scan again after this.
    pub fn rewind<'a>(
        &mut self,
        remote: &Tree,
        local: &Tree,
        ignored: &BTreeSet<FileId>,
        common: &Tree,
        journal: impl IntoIterator<Item = &'a Op>,
    ) {
        self.undone.retain(|id, old| {
            if let (Some(node), Some(old)) = (self.nodes.get_mut(id), &old) {
                (node.parent, node.name) = old.clone();
            }
            old.is_none()
        });
        // Also notes the names of what is on a detour. The next merge needs them, and by then the old
        // ones can be forgotten.
        let different = remote.differences(local);
        let local = &Local::new(self, local, ignored, &different);
        // The same for what its user has moved from there to where nobody looks.
        for id in self.left.iter().filter(|id| local.tree.get(**id).is_none()) {
            if let Some(node) = self.nodes.get(id) {
                let name = || node.name.clone();
                self.names.entry(*id).or_insert_with(name);
            }
        }
        let place = |id| self.place(id, remote);
        let is_shared = |id| self.is_shared(id);
        let places = self.nodes.iter().filter_map(|(&id, _)| {
            let (parent, name, is_folder) = place(id)?;
            // Its user can have made the folder again.
            let parent = local.folder_now(parent, place, is_shared)?;
            Some((id, (parent, name, is_folder)))
        });
        let places: Vec<_> = places.collect();
        // A folder whose place another synced one has now was not made again. As soon as the remote side
        // has forgotten that one, nothing else tells.
        let is_replaced = |&(id, (parent, name, is_folder)): &(FileId, (FileId, &str, bool))| {
            let new = local.tree.at(parent, name);
            is_folder && new.is_some_and(|new| new != id && is_shared(new))
        };
        let replaced = places.iter().filter(|place| is_replaced(place));
        let replaced: Vec<_> = replaced.map(|(id, _)| *id).collect();
        let places: BTreeSet<_> = places.into_iter().map(|(_, place)| place).collect();
        let is_synced = |id, node: &Node| {
            is_shared(id) || places.contains(&(node.parent, &*node.name, is_folder(node)))
        };
        let visible = local.tree.iter();
        let visible = visible.filter_map(|(id, _)| Some((id, local.get(id)?)));
        let synced: Vec<_> = visible.filter(|&(id, node)| is_synced(id, node)).collect();
        // Before anything else is noted about a file that left its place.
        self.update_exceptions(local);

        // What may still be from before, if the last changes did not arrive here.
        let [mut old_places, mut old_contents] = [const { BTreeSet::new() }; 2];
        let mut old_names = BTreeMap::new();
        for op in journal {
            let id = op.id();
            if let Op::Create { name, .. } | Op::Move { name, .. } = op
                && !is_detour(id, name)
            {
                old_names.insert(id, name);
            }
            let Some(node) = self.nodes.get(&id) else {
                continue;
            };
            if let Op::Create { parent, name, .. } | Op::Move { parent, name, .. } = op
                && (*parent, name) == (node.parent, &node.name)
            {
                old_places.insert(id);
            }
            if op.content().map(Kind::File) == Some(node.kind) {
                old_contents.insert(id);
            }
        }

        let ids = self.nodes.iter().map(|(&id, _)| id);
        let ids: BTreeSet<_> = ids.chain(common.iter().map(|(id, _)| id)).collect();
        for id in ids {
            let known = remote.get(id);
            // The common part can end within a detour that was sent again. No server ever showed that.
            let old = common.get(id).map(|old| {
                let name = old_names.get(&id).filter(|_| is_detour(id, &old.name));
                let name = name.map_or(&old.name, |name| *name).clone();
                Node { name, ..*old }
            });
            let Some(node) = self.nodes.get(&id) else {
                if known.is_none()
                    && let Some(old) = old
                {
                    // Deleted since then. What has its place now is no new version of it.
                    self.nodes.insert(id, old);
                    self.left.insert(id);
                }
                continue;
            };
            let place = |node: &Node| (node.parent, node.name.clone());
            let keeps_place = known.map(place) != Some(place(node)) && old_places.contains(&id);
            // A file without an old version has none after this either.
            let keeps_content = known.map(|known| known.kind) != Some(node.kind)
                && (is_folder(node) || old_contents.contains(&id));
            let Some(old) = old else {
                // Unless the deletion did not arrive here, it is new. A folder may have stayed after that
                // because of what is ignored in it.
                let has_stayed = known.is_none() && is_folder(node);
                if !crate::makes(61) && !has_stayed && (!keeps_place || !keeps_content) {
                    self.forget(id);
                }
                continue;
            };
            let kind = if keeps_content { node.kind } else { old.kind };
            let from = if keeps_place { node } else { &old };
            let new = Node {
                kind,
                ..from.clone()
            };
            if place(&new) != place(node) {
                self.left.insert(id);
            }
            self.nodes.insert(id, new);
        }
        let replaced = replaced.into_iter();
        let replaced = replaced.filter(|id| self.nodes.contains_key(id));
        self.left.extend(replaced);
        for (id, node) in synced {
            if !self.nodes.contains_key(&id) {
                // The rules did not decide about it before either.
                let exception = Exception::new(node.parent, &node.name, false);
                self.exceptions.insert(id, exception);
            }
        }
    }

    /// `id` is nowhere any more, or new on one side.
    fn forget(&mut self, id: FileId) {
        self.nodes.remove(&id);
        self.undone.remove(&id);
        self.left.remove(&id);
    }

    /// Records that the device itself has done `op`, a renaming that [`merge`] wanted. If no rule applied to
    /// this file before, none does now. A plan alone is no reason for that, because only the device knows
    /// that it was not the user who gave the file this name.
    pub fn made_room(&mut self, op: &Op) {
        if let Op::Move { id, parent, name } = op
            && let Some(exception) = self.exceptions.get_mut(id)
            && !exception.is_ignored
        {
            *exception = Exception::new(*parent, name, false);
        }
    }

    /// Records an operation that one side took over from the other. A detour changes no place, because
    /// no other device sees it.
    pub fn apply(&mut self, op: &Op) {
        match op.clone() {
            Op::Create {
                id,
                parent,
                name,
                kind,
            } => {
                self.nodes.insert(id, Node { parent, name, kind });
            }
            Op::Edit { id, content } => {
                if let Some(node) = self.nodes.get_mut(&id) {
                    node.kind = Kind::File(content);
                }
            }
            Op::Move { id, name, .. } if is_detour(id, &name) => {
                if self.nodes.contains_key(&id) {
                    self.left.insert(id);
                }
            }
            Op::Move { id, parent, name } => {
                self.undone.remove(&id);
                self.left.remove(&id);
                if let Some(node) = self.nodes.get_mut(&id) {
                    (node.parent, node.name) = (parent, name);
                }
            }
            Op::Delete { id } => self.forget(id),
        }
    }

    /// Records what both sides have alike, however it got there.
    fn agree(&mut self, id: FileId, remote: Option<&Node>, local: Option<&Node>) {
        match (remote, local) {
            (None, None) if self.nodes.contains_key(&id) => self.forget(id),
            (Some(remote), Some(local)) => {
                // Without an old version, the remote place counts as the new one. Of two contents
                // none may pass for the old one, so there is none, as in a folder.
                let mut node = self.nodes.get(&id).cloned().unwrap_or_else(|| {
                    self.undone.insert(id, None);
                    Node {
                        kind: Kind::Folder,
                        ..local.clone()
                    }
                });
                if (remote.parent, &remote.name) == (local.parent, &local.name) {
                    self.undone.remove(&id);
                    if !self.names.contains_key(&id) {
                        self.left.remove(&id);
                    }
                    (node.parent, node.name) = (remote.parent, remote.name.clone());
                }
                if remote.kind == local.kind {
                    node.kind = remote.kind;
                }
                // Storing the same again would only need memory, because clones no longer share it.
                if self.nodes.get(&id) != Some(&node) {
                    self.nodes.insert(id, node);
                }
            }
            _ => {}
        }
    }

    /// Notes which deleted folders have the names now that [`merge`] gave them.
    fn note_new_names(&mut self, local: &Local) {
        let nodes = &mut self.nodes;
        self.new_names.retain(|&id, name| {
            let Some(base) = nodes.get_mut(&id) else {
                return false;
            };
            let is_there = local
                .get(id)
                .is_some_and(|node| (node.parent, &node.name) == (base.parent, name));
            if is_there {
                base.name.clone_from(name);
                self.undone.remove(&id);
            }
            !is_there
        });
    }

    /// If the user moved something, the rules decide about it, also if it comes back later. What is
    /// not on the disk any more may be in an ignored folder. If it was synced, that means it was
    /// moved there. What got out of the way has its new place from now on. If something ignored was
    /// saved as a new file, that one stays ignored instead. Nobody looks into an ignored folder, so what
    /// was ignored in there keeps its place until the folder is somewhere else.
    fn update_exceptions(&mut self, local: &Local) {
        let node = |id| local.on_detour.get(&id).or_else(|| local.tree.get(id));
        let is_in = |node: &Node, exception: &Exception| {
            (node.parent, &node.name) == (exception.parent, &exception.name)
        };
        let is_hidden = |exception: &Exception| {
            let folder = exception.parent;
            let is_seen = local.tree.get(folder).is_some() && !local.ignored.contains(&folder);
            exception.is_ignored && folder != FileId::ROOT && !is_seen
        };
        self.keep_hidden_places(|id, exception| is_hidden(exception) && node(id).is_some());
        // Also if the server has deleted the folder. But if that is ignored by now, its user has moved
        // it, and what has its place is another one.
        let last_place = |id| match local.tree.get(id) {
            Some(_) => None,
            None => self.last_place(id),
        };
        let is_synced = |id| self.is_shared(id);
        let mut replaced = Vec::new();
        for (&id, exception) in self.exceptions.iter().chain(&self.asides) {
            // What is still about to get out of the way has not had its new place yet.
            let is_waiting = |node: &Node| {
                self.asides.get(&id).is_some_and(|aside| {
                    let may_come = aside.parent == node.parent && makes_room_as(node, &aside.name);
                    (aside != exception && is_in(node, aside)) || may_come
                })
            };
            let is_away = node(id).is_none_or(|node| !is_in(node, exception));
            if is_away
                && exception.is_ignored
                && let Some(parent) = local.folder_now(exception.parent, last_place, is_synced)
                && let Some(new) = local.tree.at(parent, &exception.name)
            {
                // Its user may have given it the old place back. Or its folder is where nobody looks, and what
                // has the place of that one now is another one, with something of the same name in it.
                let is_left = match node(id) {
                    Some(node) => !is_waiting(node),
                    None => parent == exception.parent,
                };
                let mut exception = exception.clone();
                exception.parent = parent;
                replaced.push((is_left.then_some(id), new, exception));
            }
        }
        let mut done = core::mem::take(&mut self.asides);
        let is_there = |id, exception: &Exception| node(id).is_some_and(|it| is_in(it, exception));
        done.retain(|&id, exception| is_there(id, exception) || is_hidden(exception));
        // Nobody can see which of its names something hidden had last, so both count until its folder is
        // seen.
        let is_unsure = |id: &FileId, exception: &mut Exception| !is_there(*id, exception);
        self.asides = done.extract_if(.., is_unsure).collect();
        self.exceptions.append(&mut done);
        self.exceptions.retain(|&id, exception| match node(id) {
            Some(node) if crate::makes(21) && exception.is_ignored => {
                exception.parent = node.parent;
                exception.name.clone_from(&node.name);
                true
            }
            Some(node) => is_in(node, exception),
            None => exception.is_ignored && (!is_place(id) || is_hidden(exception)),
        });
        // All of them first, because one can have taken the place of another, as with old logs.
        for old in replaced.iter().filter_map(|(old, ..)| old.as_ref()) {
            self.exceptions.remove(old);
        }
        for (_, new, exception) in replaced {
            if local.ignored.contains(&new) {
                self.exceptions.entry(new).or_insert(exception);
            }
        }
    }

    /// Only the user of this device decides that something ignored is sent: by moving it, or by changing
    /// what the rules here say about it. If others change something about the rules, or move a folder
    /// above, it stays ignored, and what they forbid counts at once.
    ///
    /// Call this after every [`merge`] with the same trees and the same `held`, and store both together. But
    /// not if that [gives a folder another id](Aside::gives_new_id): what is ignored in there is not known
    /// yet, and until the next merge nothing comes from others.
    ///
    /// `ignored` is what the last scan left out because of the rules, or because of this, each with
    /// [`Rules::said`](crate::Rules::said).
    pub fn keep_ignored(
        &mut self,
        remote: &Tree,
        local: &Tree,
        ignored: &BTreeMap<FileId, Option<Said>>,
        held: &Held,
    ) {
        let mut exceptions = core::mem::take(&mut self.exceptions);
        // What is visible again was allowed by its user.
        exceptions.retain(|id, exception| {
            exception.changed.is_empty() || local.get(*id).is_none() || ignored.contains_key(id)
        });
        // Also those of which only the place is left.
        for exception in exceptions.values_mut() {
            let changed = self.changed_rules(exception.parent, remote, local, held);
            if changed.is_none_or(|changed| !changed.is_empty()) {
                exception.said.clear();
            }
        }
        for (&id, &said) in ignored {
            let Some(node) = local.get(id) else {
                continue;
            };
            let changed = self.changed_rules(node.parent, remote, local, held);
            let mut changed = changed.unwrap_or_default();
            // A file with rules that ignores itself does so again if its user puts it back.
            changed.retain(|file| file.id != id);
            let is_there = |it: &&Exception| {
                (it.parent, &it.name) == (node.parent, &node.name) && it.is_ignored
            };
            let old = exceptions.get(&id).filter(is_there).cloned();
            if old.as_ref().is_some_and(|old| old.changed.is_empty()) {
                continue; // It made room, so that has nothing to do with rules.
            }
            if !changed.is_empty() {
                let new = || Exception::new(node.parent, &node.name, true);
                let mut exception = old.unwrap_or_else(new);
                exception.said.clear();
                changed.retain(|file| !exception.changed.contains(file));
                exception.changed.append(&mut changed);
                exceptions.insert(id, exception);
                continue;
            }
            let Some(mut exception) = old else {
                continue;
            };
            // Its user edited the rules before others could delete them, or put them back. Not if others
            // had changed something before that, because then it is not said that a rule matched.
            let is_own = |file: &RuleFile| {
                local.at(file.parent, &file.name) == Some(file.id) && remote.get(file.id).is_none()
            };
            let is_decided = exception.said().is_none() && exception.changed.iter().all(is_own);
            if let Some(said) = said.filter(|_| !is_decided) {
                exception.set_said(said);
                exceptions.insert(id, exception);
            } else {
                exceptions.remove(&id);
            }
        }
        self.exceptions = exceptions;
    }

    /// What others have changed about the rules for what is in `folder`, but is not on this disk yet.
    /// `None` if that cannot be said, because nobody looks into the folder.
    fn changed_rules(
        &self,
        mut folder: FileId,
        remote: &Tree,
        local: &Tree,
        held: &Held,
    ) -> Option<Vec<RuleFile>> {
        let is_on_its_way = |id| {
            let (new, here) = (remote.get(id), local.get(id));
            // Others can have moved it back meanwhile.
            let is_on_detour = here.is_some_and(|node| is_detour(id, &node.name));
            (new != self.get(id) || is_on_detour)
                && new != here
                && !held.repositories.keep_out(id, remote, local)
        };
        let mut changed = Vec::new();
        loop {
            for name in RULE_FILES {
                let here = local.at(folder, name);
                // While this one cannot get out of the way, those of others do not come here.
                let is_held = here.is_some_and(|id| held.names.contains(&id));
                let there = remote.at(folder, name).filter(|_| !is_held);
                if let Some(id) = here.or(there)
                    && here.into_iter().chain(there).any(is_on_its_way)
                {
                    // If its user edits it later, that wins against a deletion, but others may have written
                    // the rest of it.
                    let is_deleted = remote.get(id).is_none();
                    let name = if is_deleted { name } else { "" };
                    changed.push(RuleFile {
                        id,
                        parent: folder,
                        name: name.into(),
                    });
                }
            }
            if folder == FileId::ROOT {
                return Some(changed);
            }
            let node = local.get(folder)?;
            // One that others deleted only stays because of what is ignored in it.
            if remote.get(folder).is_some() && is_on_its_way(folder) {
                changed.push(RuleFile {
                    id: folder,
                    parent: node.parent,
                    name: String::new(),
                });
            }
            folder = node.parent;
        }
    }

    /// Something was ignored in a folder where nobody looks any more, and now it is somewhere else. What
    /// took its place in there stays ignored, whatever is noted about the old one from now on. So the place
    /// gets an id of its own, until its folder is seen again.
    fn keep_hidden_places(&mut self, has_left: impl Fn(FileId, &Exception) -> bool) {
        let mut places = Vec::new();
        for exceptions in [&mut self.exceptions, &mut self.asides] {
            places.extend(exceptions.extract_if(.., |id, exception| has_left(*id, exception)));
        }
        for (FileId(old), exception) in places {
            let mut id = FileId(((old >> 64) << 64) | u128::from(PLACE));
            while self.exceptions.contains_key(&id) {
                id = FileId(id.0.wrapping_add(1 << 64));
            }
            self.exceptions.insert(id, exception);
        }
    }

    /// If the user moved or deleted something after its move was undone, that is a new change, so
    /// its old place counts again.
    fn restore_old_places(&mut self, local: &Local) {
        let nodes = &mut self.nodes;
        self.undone.retain(|&id, place| {
            let (Some(base), Some(place)) = (nodes.get_mut(&id), &place) else {
                return nodes.contains_key(&id);
            };
            let is_there = local
                .get(id)
                .is_some_and(|node| (node.parent, &node.name) == (base.parent, &base.name));
            if !is_there {
                (base.parent, base.name) = place.clone();
            }
            is_there
        });
    }
}

impl Record {
    const NOTHING: Self = Self {
        node: None,
        name: None,
        undone: None,
        has_left: false,
        new_name: None,
        exception: None,
        aside: None,
        is_expected: false,
    };
}

/// The local tree, in which everything on a detour, and what replaced it there, still has the name
/// from before.
struct Local<'a> {
    tree: &'a Tree,
    on_detour: BTreeMap<FileId, Node>,
    ignored: &'a BTreeSet<FileId>,
}

impl<'a> Local<'a> {
    /// The server has no detours, so only what is different there can be on one.
    fn new(
        synced: &mut Synced,
        tree: &'a Tree,
        ignored: &'a BTreeSet<FileId>,
        different: &[FileId],
    ) -> Self {
        let on_detour: BTreeMap<_, _> = different
            .iter()
            .filter_map(|&id| Some((id, tree.get(id)?)))
            .filter_map(|(id, node)| {
                let old = if is_detour(id, &node.name) {
                    id
                } else {
                    synced.replaced(id, &node.name)?
                };
                let names = [id, old].iter().find_map(|id| synced.names.get(id));
                let name = names.or(synced.get(old).map(|old| &old.name))?.clone();
                Some((id, Node { name, ..*node }))
            })
            .collect();
        // What its user has moved to where nobody looks still has the name of its detour when it comes back.
        synced.names.retain(|id, _| tree.get(*id).is_none());
        if crate::makes(27) {
            synced.names.clear();
        }
        let names = on_detour.iter().map(|(&id, node)| (id, node.name.clone()));
        synced.names.extend(names);
        Self {
            tree,
            on_detour,
            ignored,
        }
    }

    /// `None` for what is ignored, because it is not part of the sync.
    fn get(&self, id: FileId) -> Option<&Node> {
        if self.ignored.contains(&id) {
            return None;
        }
        self.on_detour.get(&id).or_else(|| self.tree.get(id))
    }

    /// The folder that is now where `id` was: itself, or a new one with the same name if its user
    /// deleted it and made it again. `place` says where a folder was. One that is synced was only moved
    /// there, so it is another one, as for [`crate::Scan`].
    fn folder_now<'b>(
        &self,
        id: FileId,
        place: impl Fn(FileId) -> Option<(FileId, &'b str, bool)>,
        is_synced: impl Fn(FileId) -> bool,
    ) -> Option<FileId> {
        let mut names = Vec::new();
        let mut gone = BTreeSet::new();
        let mut above = id;
        while above != FileId::ROOT && self.get(above).is_none() {
            // The places can form a circle, see [`Synced`].
            if !gone.insert(above) {
                return None;
            }
            let (parent, name, _) = place(above)?;
            names.push(name);
            above = parent;
        }
        let mut names = names.into_iter().rev();
        names.try_fold(above, |folder, name| {
            self.tree.at(folder, name).filter(|&id| !is_synced(id))
        })
    }
}

/// Something that has to get out of the way on the local side before anything is synced, because the
/// server has another version of the same file, or another file with the same name. Or something
/// that has to end its detour there, because the server has no place for it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Aside {
    pub id: FileId,
    /// Either renames `id`, or creates a copy beside it with the same bytes. Legal in the local
    /// tree. It counts as a change by the user, so it is not recorded in [`Synced`].
    ///
    /// Or creates a folder where the folder `id` is, which is ignored or has to stay because of what
    /// is ignored in it. Then that one gets the new id instead, which has to be stored together with
    /// [`Synced::change_id`] and [`Synced::apply`], and a new scan is needed.
    pub op: Op,
}

impl Aside {
    /// Whether this only gives a folder another id. That comes first, so [`merge`] returns nothing else with
    /// it, and nothing on the disk changes.
    pub fn gives_new_id(&self) -> bool {
        matches!(self.op, Op::Create { .. }) && self.op.content().is_none()
    }
}

/// What could not get out of the way now. The next plan does without that, so of these files only what
/// it allows may be synced. Everything else goes on, except for what relies on it.
#[derive(Debug, Default)]
pub struct Held {
    /// Files without a copy.
    copies: BTreeSet<FileId>,
    /// What still has the name that something else should have.
    names: BTreeSet<FileId>,
    /// What others change in these does not get here either.
    pub repositories: Repositories,
}

impl Held {
    /// `aside` was not possible.
    pub fn insert(&mut self, aside: &Aside) {
        let is_copy = aside.op.content().is_some();
        let ids = if is_copy {
            &mut self.copies
        } else {
            &mut self.names
        };
        ids.insert(aside.id);
    }

    /// Whether `op` of a plan may be done on the local side. A file without a copy must not be
    /// replaced or deleted, even if there is space again. And if the plan gave something its new
    /// name, that would be recorded as a move by the other side.
    pub fn allows_local(&self, op: &Op) -> bool {
        let id = op.id();
        (!self.copies.contains(&id) || matches!(op, Op::Move { .. })) && self.allows_remote(op)
    }

    /// Whether `op` of a plan may be sent. A new name that is not there yet must not be, because then
    /// the old one would look like a move by the user.
    pub fn allows_remote(&self, op: &Op) -> bool {
        !self.names.contains(&op.id()) || matches!(op, Op::Edit { .. })
    }
}

/// The tree with the changes of both sides, which both should become. If they contradict each
/// other, the remote side keeps its place, name and content, because others may have them already,
/// and a change wins against a deletion.
///
/// `ignored` is what [`Scan`](crate::Scan) found in `local` that is not synced. It is not in the
/// outcome, see [`with_ignored`], and its content does not matter. Nothing in `remote` may have its
/// id: scan again, and what is still ignored then needs a new one, see [`Synced::separate`].
///
/// [`Synced`] has to be stored before anything is done on either side. Together with that, whatever
/// has the id of something that will be created on the local side needs a new one too. It is in an
/// ignored folder, so it is not in `local`.
///
/// What is never synced counts as deleted in `remote`, see [`is_never_synced`](crate::is_never_synced).
///
/// `held` is what could not get out of the way. The tree does without these copies, but has the new
/// names, so the plans for both sides may only do what [`Held`] allows.
///
/// # Errors
/// What has to be done on the local side first. Then merge again, until there is a tree.
pub fn merge(
    synced: &mut Synced,
    remote: &Tree,
    local: &Tree,
    ignored: &BTreeSet<FileId>,
    held: &Held,
) -> Result<Tree, Vec<Aside>> {
    let different = remote.differences(local);
    // Before anything about their places changes.
    let replacements = replacements(synced, remote, local, ignored, &different);
    let local = &Local::new(synced, local, ignored, &different);
    synced.note_places(local);
    // Everything else is alike on both sides and was so at the last sync, so it stays as it is. Nor is
    // the folder missing in which it is, because both sides have that too.
    let mut ids: BTreeSet<FileId> = different.into_iter().collect();
    ids.extend(remote.nodes.differences(&synced.nodes));
    ids.extend(ignored.iter().chain(synced.undone.keys()));
    ids.extend(&synced.left);
    let remote = &without_foreign(remote, &mut ids);
    let mut nodes = remote.nodes.clone();
    let mut overruled = Vec::new();
    let mut conflicts = Vec::new();
    for &id in &ids {
        nodes.remove(&id);
        if local.get(id).is_none()
            && let Some((parent, name, was_folder)) = synced.place(id, remote)
            && let Some(parent) = local.folder_now(
                parent,
                |id| synced.place(id, remote),
                |id| synced.is_shared(id),
            )
            && let Some(new) = local.tree.at(parent, name)
            && !ignored.contains(&new)
            && local.tree.get(new).map(is_folder) == Some(was_folder)
        {
            // Saved as a new file. As soon as the old one is deleted, nothing else knows the place.
            let exception = Exception::new(parent, name, false);
            synced.exceptions.insert(new, exception);
        }
        synced.agree(id, remote.get(id), local.get(id));
        let has_moved = |id: FileId| {
            let nodes = synced.get(id).zip(local.get(id));
            nodes.is_some_and(|(old, new)| is_folder(new) && old.parent != new.parent)
        };
        let loses_move = crate::makes(10)
            && has_moved(id)
            && local.get(id).is_some_and(|node| has_moved(node.parent))
            || crate::makes(44) && local.get(id).is_some_and(|node| !is_folder(node))
            || crate::makes(67) && local.get(id).is_some_and(is_folder);
        let node = match (synced.get(id), remote.get(id), local.get(id)) {
            (_, None, None) => continue,
            (Some(base), Some(remote), Some(local)) => {
                let (mut node, is_conflict) = merge_node(base, remote, local);
                if loses_move {
                    (node.parent, node.name) = (remote.parent, remote.name.clone());
                }
                if is_conflict {
                    conflicts.push((id, local));
                }
                node
            }
            (None, Some(node), _) | (None, _, Some(node)) => node.clone(),
            (_, Some(node), _) | (_, _, Some(node)) => {
                let is_kept = crate::makes(68) && is_folder(node) && id.0 % 8 == 0;
                if crate::makes(62) || !is_kept && !outlives_deletion(synced, remote, local, id) {
                    continue;
                }
                overruled.push(id);
                node.clone()
            }
        };
        nodes.insert(id, node);
    }
    overruled.extend(connect(synced, &ids, &mut nodes, remote, local));
    for id in overruled {
        // From now on it is new on the side that deleted it. Otherwise what is below a moved
        // folder would look deleted again as soon as that folder is back.
        synced.forget(id);
        if let Some(node) = local.get(id) {
            let exception = Exception::new(node.parent, &node.name, false);
            synced.exceptions.insert(id, exception);
        }
    }
    // The names of the copies. Two files can want the same one if one of them is on a detour.
    let mut taken = BTreeSet::new();
    let copies: Vec<Aside> = conflicts
        .into_iter()
        .filter(|(id, _)| !held.copies.contains(id) && !crate::makes(42) && !crate::makes(63))
        .filter_map(|(id, node)| copy(synced, &nodes, remote, local, &mut taken, id, node))
        .collect();
    let is_possible = |aside: &Aside| !held.names.contains(&aside.id);
    let (merged, mut asides) = build(&ids, &nodes, remote, local);
    asides.retain(is_possible);
    let (_, mut in_the_way) = add_ignored(synced, &merged, local.tree, ignored);
    in_the_way.retain(is_possible);
    let result = if in_the_way.iter().any(Aside::gives_new_id) {
        // Before anything else, see `keep_ignored`. What is noted about a folder says nothing about what is
        // in it, so after that it could not become the same as a new one.
        in_the_way.retain(Aside::gives_new_id);
        Err(in_the_way)
    } else if copies.is_empty() {
        if asides.is_empty() {
            asides = in_the_way;
            for Aside { id, op } in &asides {
                if let Op::Move { name, .. } = op
                    && !ignored.contains(id)
                {
                    synced.new_names.insert(*id, name.clone());
                }
            }
        }
        keep_ignored_within(synced, local, &asides);
        if asides.is_empty() {
            Ok(merged)
        } else {
            Err(asides)
        }
    } else {
        Err(copies)
    };
    let is_new = |id: &FileId| {
        let merged = result.as_ref().ok();
        merged.is_some_and(|merged| merged.get(*id).is_some()) && local.get(*id).is_none()
    };
    synced.expected = ids.into_iter().filter(is_new).collect();
    for aside in result.as_ref().err().into_iter().flatten() {
        let (Op::Create {
            id, parent, name, ..
        }
        | Op::Move { id, parent, name }) = &aside.op
        else {
            continue;
        };
        let is_ignored = *id == aside.id && ignored.contains(id);
        // Its user can give it the same name before that, and then the rules decide. So this only counts
        // once it is done, see `made_room`.
        if *id == aside.id && !is_ignored {
            if let Some(node) = local.get(*id).filter(|_| replacements.contains(id)) {
                let exception = Exception::new(node.parent, &node.name, false);
                synced.exceptions.entry(*id).or_insert(exception);
            }
            continue;
        }
        let exception = Exception::new(*parent, name, is_ignored);
        synced.asides.insert(*id, exception);
    }
    result
}

/// What was saved as a new file in the place of something synced, which can still be there with another name.
/// No rule applies to that.
fn replacements(
    synced: &Synced,
    remote: &Tree,
    local: &Tree,
    ignored: &BTreeSet<FileId>,
    different: &[FileId],
) -> BTreeSet<FileId> {
    let scan = Scan::new(synced, remote);
    let new = different.iter().copied();
    let new = new.filter(|id| !synced.is_shared(*id) && !ignored.contains(id));
    new.filter(|&id| {
        local
            .get(id)
            .is_some_and(|node| scan.is_replacement(id, node))
    })
    .collect()
}

/// What the local side should become: `merged`, together with everything that is ignored there and
/// the folders it is in, even if they are deleted everywhere else. What `merge` had to hold has the
/// name here that it should get.
pub fn with_ignored(
    synced: &Synced,
    merged: &Tree,
    local: &Tree,
    ignored: &BTreeSet<FileId>,
) -> Tree {
    add_ignored(synced, merged, local, ignored).0
}

/// Notes what is ignored in a folder that has to make room. A rule like `/web/.env` does not match
/// `web (conflict)/.env`, but its user has not moved it.
fn keep_ignored_within(synced: &mut Synced, local: &Local, asides: &[Aside]) {
    // Not those that get their old name back after a detour.
    let renamed = asides.iter().filter_map(|aside| match &aside.op {
        Op::Move { id, name, .. } => (local.get(*id)?.name != *name).then_some(*id),
        _ => None,
    });
    let renamed: BTreeSet<FileId> = renamed.collect();
    if renamed.is_empty() {
        return;
    }
    for &id in local.ignored {
        let above = |id: &FileId| Some(local.tree.get(*id)?.parent);
        if let Some(node) = local.tree.get(id)
            && iter::successors(Some(node.parent), above).any(|id| renamed.contains(&id))
        {
            let exception = Exception::new(node.parent, &node.name, true);
            synced.exceptions.insert(id, exception);
        }
    }
}

fn is_place(id: FileId) -> bool {
    id.0 & u128::from(u64::MAX) == u128::from(PLACE)
}

fn is_folder(node: &Node) -> bool {
    node.kind == Kind::Folder
}

/// See [`with_ignored`]. Also returns what has to be done first if something ignored is in the way.
fn add_ignored(
    synced: &Synced,
    merged: &Tree,
    local: &Tree,
    ignored: &BTreeSet<FileId>,
) -> (Tree, Vec<Aside>) {
    let mut tree = merged.clone();
    let mut asides = Vec::new();
    for &id in ignored {
        let mut missing = vec![];
        let mut above = id;
        while let Some(node) = local.get(above)
            && tree.get(above).is_none()
        {
            missing.push((above, node));
            above = node.parent;
        }
        while let Some((id, old)) = missing.pop() {
            let mut node = old.clone();
            if is_detour(id, &node.name)
                && let Some(name) = synced.names.get(&id)
            {
                node.name = name.clone();
            }
            if (tree.get(node.parent)).is_some_and(|parent| parent.kind != Kind::Folder) {
                // The folder became a file with the same id, which should not happen.
                node.parent = FileId::ROOT;
            }
            let Some(other) = tree.at(node.parent, &node.name) else {
                tree.create(id, node.parent, &node.name, node.kind)
                    .expect("the name is free and the parent is a folder");
                continue;
            };
            let is_new_folder = local.get(other).is_none()
                && merged.get(other).map(|node| node.kind) == Some(Kind::Folder);
            let is_same_folder = is_new_folder
                && node == *old
                && node.kind == Kind::Folder
                && synced.exception(id, node.parent, &node.name) != Some(true);
            let name = conflict_name(&node, |name| {
                tree.at(node.parent, name).is_some() || local.at(old.parent, name).is_some()
            });
            tree.create(id, node.parent, &name, node.kind)
                .expect("the name is free and the parent is a folder");
            let parent = old.parent;
            let op = if is_same_folder {
                let (id, name, kind) = (other, node.name, node.kind);
                Op::Create {
                    id,
                    parent,
                    name,
                    kind,
                }
            } else {
                Op::Move { id, parent, name }
            };
            asides.push(Aside { id, op });
        }
    }
    (tree, asides)
}

/// Merges place and content one by one. Also says whether both sides changed the content.
fn merge_node(base: &Node, remote: &Node, local: &Node) -> (Node, bool) {
    let has_base_place = (base.parent, &base.name) == (remote.parent, &remote.name);
    let place = if has_base_place { local } else { remote };
    let content = if remote.kind == base.kind {
        local
    } else {
        remote
    };
    let node = Node {
        parent: place.parent,
        name: place.name.clone(),
        kind: content.kind,
    };
    (node, ![base.kind, content.kind].contains(&local.kind))
}

/// Whether `id`, which only one side deleted, stays because the other one edited or moved it. If
/// that one moved a folder that was deleted too, everything in it stays.
fn outlives_deletion(synced: &Synced, remote: &Tree, local: &Local, id: FileId) -> bool {
    let is_remote = remote.get(id).is_some();
    let get = |is_remote, id| {
        if is_remote {
            remote.get(id)
        } else {
            local.get(id)
        }
    };
    let changed = |above: FileId, is_changed: fn(&Node, &Node) -> bool| {
        let (old, new) = (synced.get(above), get(is_remote, above));
        old.zip(new).is_some_and(|(old, new)| is_changed(old, new))
    };
    let is_copy = |is_remote| get(is_remote, id).is_some_and(|it| it.name.contains("(conflict"));
    crate::makes(50) && (is_copy(true) || is_copy(false))
        || !crate::makes(43) && changed(id, |old, new| old.kind != new.kind)
        || iter::successors(Some(id), |&above| Some(get(is_remote, above)?.parent))
            .take_while(|&above| get(!is_remote, above).is_none())
            .any(|above| {
                changed(above, |old, new| {
                    (old.parent, &old.name) != (new.parent, &new.name)
                })
            })
}

/// Makes sure that all of `ids` can be reached from the root. A deleted folder comes back if
/// something is in it, and if both sides moved folders into each other, a local move is undone.
/// Returns the folders that came back.
fn connect(
    synced: &mut Synced,
    ids: &BTreeSet<FileId>,
    nodes: &mut Map<FileId, Node>,
    remote: &Tree,
    local: &Local,
) -> Vec<FileId> {
    let mut restored = Vec::new();
    let all = ids;
    let mut connected = BTreeSet::from([FileId::ROOT]);
    let ids = ids.iter().filter(|id| nodes.contains_key(id));
    for id in ids.copied().collect::<Vec<_>>() {
        let mut way = BTreeSet::new();
        let mut above = id;
        while !connected.contains(&above) {
            if !way.insert(above) {
                // The remote tree has no circle, so something in this one is elsewhere there. If the old
                // place of that is in the circle too, its user would lose this move for nothing.
                let circle = iter::successors(Some(above), |id| Some(nodes.get(id)?.parent));
                let mut moved = circle.take(way.len()).filter_map(|id| {
                    let old = remote.get(id)?;
                    (old.parent != nodes.get(&id)?.parent).then_some((id, old))
                });
                let is_open = |&(id, old): &(FileId, &Node)| {
                    let parent = |id: &FileId| {
                        let node = nodes.get(id).or(remote.get(*id)).or(local.get(*id))?;
                        Some(node.parent)
                    };
                    let mut seen = BTreeSet::new();
                    let above = iter::successors(Some(old.parent), parent);
                    let mut above = above.take_while(|above| seen.insert(*above));
                    !above.any(|above| above == id)
                };
                let first = moved.clone().next();
                let in_circle: Vec<_> = moved.clone().collect();
                let moved = moved.find(is_open).filter(|_| !crate::makes(11)).or(first);
                let (moved, old) = moved.expect("one side alone has no circle");
                let mut undone = vec![(moved, old)];
                if crate::makes(12) {
                    let mut others = in_circle.into_iter();
                    undone.extend(others.find(|(id, _)| *id != moved));
                }
                if crate::makes(13) {
                    let mut others = all.iter().filter_map(|&id| {
                        let (old, node) = (remote.get(id)?, nodes.get(&id)?);
                        let is_other = !way.contains(&id) && !connected.contains(&id);
                        let has_moved = old.parent != node.parent && is_folder(node);
                        (is_other && has_moved).then_some((id, old))
                    });
                    undone.extend(others.next());
                }
                for (moved, old) in undone {
                    if let (Some(node), Some(base)) =
                        (nodes.get_mut(&moved), synced.nodes.get_mut(&moved))
                    {
                        // From now on the local place is the old one. Otherwise the move would count
                        // again as soon as another one that was undone too no longer closes a circle.
                        let old_name = core::mem::replace(&mut base.name, node.name.clone());
                        let old_parent = core::mem::replace(&mut base.parent, node.parent);
                        synced.undone.insert(moved, Some((old_parent, old_name)));
                        (node.parent, node.name) = (old.parent, old.name.clone());
                    }
                }
                way.clear();
                above = id;
                continue;
            }
            let node = nodes.get(&above).cloned().unwrap_or_else(|| {
                restored.push(above);
                let folder = remote.get(above).or(local.get(above));
                let folder = folder.expect("the side with the child has the folder");
                nodes.insert(above, folder.clone());
                folder.clone()
            });
            let parent = node.parent;
            if (nodes.get(&parent)).is_some_and(|node| node.kind != Kind::Folder) {
                // One side replaced the folder by a file with the same id, which should not happen.
                let parent = FileId::ROOT;
                nodes.insert(above, Node { parent, ..node });
                break;
            }
            above = parent;
        }
        connected.append(&mut way);
    }
    restored
}

/// The copy that keeps the local version of `id`. `None` if there is nothing to keep, or if it was
/// made already.
fn copy(
    synced: &Synced,
    nodes: &Map<FileId, Node>,
    remote: &Tree,
    local: &Local,
    taken: &mut BTreeSet<(FileId, String)>,
    id: FileId,
    node: &Node,
) -> Option<Aside> {
    let Kind::File(Content(hash)) = node.kind else {
        return None;
    };
    // Made from the file and its content, so that the copy is found again after a restart, and two
    // devices with the same version make the same copy.
    let [half, _] = *hash.as_chunks::<16>().0 else {
        return None;
    };
    let first = id.0.wrapping_add(u128::from_le_bytes(half));
    // A copy may be gone again, so a free id does not mean that no later one has the version. Ids
    // are random, so nothing else is this close.
    let is_made = nodes
        .iter_from(&FileId(first))
        .take_while(|(other, _)| other.0 - first < 1 << 32)
        .any(|(_, other)| other.kind == node.kind);
    if is_made {
        return None;
    }
    let mut copy = FileId(first);
    let is_taken = |id| {
        id == FileId::ROOT || [remote.get(id), local.tree.get(id), synced.get(id)] != [None; 3]
    };
    while is_taken(copy) {
        copy = FileId(copy.0.wrapping_add(1));
    }
    let name = conflict_name(node, |name| {
        let mut trees = [remote, local.tree].into_iter();
        taken.contains(&(node.parent, name.into()))
            || trees.any(|tree| tree.at(node.parent, name).is_some())
    });
    taken.insert((node.parent, name.clone()));
    let op = Op::Create {
        id: copy,
        parent: node.parent,
        name,
        kind: node.kind,
    };
    Some(Aside { id, op })
}

/// Builds the tree of `nodes`, which are those of `remote` except for `ids`. If two nodes have the same
/// place, the one that is there on the remote side keeps it, and the other one needs a new name on the
/// local side first. So does what is on a detour there, unless its place is on the remote side.
fn build(
    ids: &BTreeSet<FileId>,
    nodes: &Map<FileId, Node>,
    remote: &Tree,
    local: &Local,
) -> (Tree, Vec<Aside>) {
    let mut merged = remote.clone();
    let mut children: BTreeMap<FileId, Vec<(FileId, Node)>> = BTreeMap::new();
    for &id in ids {
        merged.take(id);
        if let Some(node) = nodes.get(&id) {
            let siblings = children.entry(node.parent).or_default();
            siblings.push((id, node.clone()));
        }
    }
    let mut renames = Vec::new();
    for (parent, nodes) in children {
        let (first, rest): (Vec<_>, Vec<_>) = nodes
            .into_iter()
            .partition(|(id, node)| remote.at(parent, &node.name) == Some(*id));
        let mut without_name = Vec::new();
        let is_local_place = |id, name: &str| {
            let node = local.get(id);
            node.is_some_and(|node| (node.parent, &*node.name) == (parent, name))
        };
        for (id, node) in first.into_iter().chain(rest) {
            let ends_detour = local.on_detour.contains_key(&id)
                && is_local_place(id, &node.name)
                && remote.at(parent, &node.name) != Some(id);
            if merged.at(parent, &node.name).is_some()
                || ends_detour && local.tree.at(parent, &node.name).is_some()
            {
                without_name.push((id, node));
                continue;
            }
            if ends_detour {
                let name = node.name.clone();
                let op = Op::Move { id, parent, name };
                renames.push(Aside { id, op });
            }
            merged.put(id, node);
        }
        for (id, node) in without_name {
            let name = conflict_name(&node, |name| {
                let mut trees = [&merged, remote, local.tree].into_iter();
                trees.any(|tree| tree.at(parent, name).is_some())
            });
            if is_local_place(id, &node.name) {
                let name = name.clone();
                let op = Op::Move { id, parent, name };
                renames.push(Aside { id, op });
            }
            merged.put(id, Node { name, ..node });
        }
    }
    (merged, renames)
}

/// The name of `node` with a remark that nothing else is called. The extension of a file stays, so
/// that it still opens with the same program. What is too long for a file system is cut.
fn conflict_name(node: &Node, is_taken: impl Fn(&str) -> bool) -> String {
    let mut name = with_remark(node, " (conflict)");
    let mut number = 1;
    while is_taken(&name) {
        number += 1;
        name = with_remark(node, &format!(" (conflict {number})"));
    }
    name
}

/// Whether `name` is one that [`conflict_name`] can give to `node`.
fn makes_room_as(node: &Node, name: &str) -> bool {
    let start = name.rfind(" (conflict");
    let remark = start.and_then(|start| name[start..].split_inclusive(')').next());
    remark.is_some_and(|remark| with_remark(node, remark) == name)
}

fn with_remark(node: &Node, remark: &str) -> String {
    let (stem, extension) = match node.name.rfind('.') {
        Some(dot) if dot > 0 && node.kind != Kind::Folder => node.name.split_at(dot),
        _ => (&*node.name, ""),
    };
    let space = MAX_NAME.saturating_sub(remark.len());
    let extension = &extension[..extension.floor_char_boundary(space)];
    let stem = &stem[..stem.floor_char_boundary(space - extension.len())];
    format!("{stem}{remark}{extension}")
}
