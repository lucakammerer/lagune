use std::{
    collections::{BTreeMap, BTreeSet},
    iter,
    ops::Range,
};

use engine::{FileId, RULE_FILES};

use crate::{
    Ids,
    disk::{Item, Items},
    server::Server,
};

/// A part of the synced folder that a change writes or relies on. Moving a file and editing it
/// touch different parts, so two users can do both at once.
#[derive(PartialEq, Eq)]
pub enum Part {
    Existence(FileId),
    Place(FileId),
    Content(FileId),
    /// A name in a folder, taken or free.
    Name(FileId, String),
    /// What decides whether something is ignored after a move.
    Rules,
}

type Place = (FileId, String);

struct Touch {
    device: usize,
    /// Which change this belongs to.
    change: usize,
    part: Part,
    is_write: bool,
}

/// One user per device. They change things before they see what the others did. As long as they do
/// not contradict each other, it is known what everything has to look like in the end, and an
/// engine cannot pass just because all devices agree on something wrong.
pub struct Users {
    pub wanted: Items,
    /// Otherwise a change that contradicts another one is dropped.
    pub may_contradict: bool,
    /// What one of them moves can be ignored because of a rule of another one.
    pub have_rules: bool,
    /// Then they also use the newest of the files with rules.
    pub have_all_rules: bool,
    /// They did since the last pause, so `wanted` is only one of many good outcomes.
    pub contradicted: bool,
    /// What the changes were about that contradicted each other since the last pause. How the rest
    /// has to end is still known.
    pub disputed: Ids,
    /// What of that has a new id since then. How it has to end is known, but what is in it may come back.
    pub disputed_before: Ids,
    /// Everything a user ever wanted. What else there is comes from the engine.
    pub known: Ids,
    /// What a user deleted that was wanted. Only for the review.
    deleted: Ids,
    /// Which users deleted something since the last pause, without those whose deletion lost, see
    /// [`Users::overrule`].
    deletions: BTreeMap<FileId, BTreeSet<usize>>,
    /// What everybody had after the last pause.
    pub settled: Items,
    /// Every place where a user had a folder since the last pause, if that user has moved it.
    pub moves: BTreeMap<FileId, BTreeMap<usize, Vec<Place>>>,
    /// What users have saved in which file since the last pause.
    pub edits: BTreeSet<(FileId, Option<Vec<u8>>)>,
    /// What every change was about.
    changes: Vec<Ids>,
    /// The bytes that no user replaced or deleted after seeing them. Bytes that were written
    /// twice are left out, because it is not known which of the two a user meant.
    pub latest: BTreeSet<Vec<u8>>,
    /// Folders that are deleted, but had to stay on a disk. If its user puts something in one, or
    /// what is in it is not ignored any more, it comes back.
    pub returned: Ids,
    /// What had the same place as something else on another device, where only one is ignored or
    /// was until now. If they meet, one of them has to make room.
    pub collided: Ids,
    /// The names of what was on a detour when its user moved it to where it is ignored.
    pub names: BTreeSet<String>,
    /// The files that ever had rules for a user. The server may never have heard of such a name.
    rules: Ids,
    /// What a device got just before it was killed. It does not know that its user has seen it, so a
    /// change of it contradicts the others. Usually `log` says so too, but not if it had been ignored
    /// until the rules changed on another device.
    pub not_recorded: Option<Vec<Part>>,
    written: BTreeSet<Vec<u8>>,
    log: Vec<Touch>,
    /// How long the log was when a device had last sent everything.
    sent: Vec<usize>,
    /// For every device: up to where in the log it has what each of the others did.
    arrived: Vec<Vec<usize>>,
    /// For every device: where in the log is what its own user did, but what it does not have any more,
    /// because its computer went back to a snapshot. That is like what others did.
    forgotten: Vec<Range<usize>>,
}

/// What a computer that goes back to a snapshot knows then.
#[derive(Clone)]
pub struct Known {
    sent: usize,
    arrived: Vec<usize>,
}

impl Users {
    pub fn new(devices: usize) -> Self {
        Self {
            wanted: Items::new(),
            may_contradict: false,
            have_rules: false,
            have_all_rules: false,
            returned: Ids::new(),
            collided: Ids::new(),
            names: BTreeSet::new(),
            rules: Ids::new(),
            not_recorded: None,
            contradicted: false,
            disputed: Ids::new(),
            disputed_before: Ids::new(),
            known: Ids::new(),
            deleted: Ids::new(),
            deletions: BTreeMap::new(),
            settled: Items::new(),
            moves: BTreeMap::new(),
            edits: BTreeSet::new(),
            changes: Vec::new(),
            latest: BTreeSet::new(),
            written: BTreeSet::new(),
            log: Vec::new(),
            sent: vec![0; devices],
            arrived: vec![vec![0; devices]; devices],
            forgotten: vec![0..0; devices],
        }
    }

    pub fn known_by(&self, device: usize) -> Known {
        Known {
            sent: self.sent[device],
            arrived: self.arrived[device].clone(),
        }
    }

    /// The computer went back. What its user did since, or had not sent yet at that time, may be gone or
    /// not. `unsent` is what the snapshot has of that, and what was only on this disk until now. If nobody
    /// wants it as it is in the `snapshot`, the device sends that as a change, and the others do not know it
    /// yet.
    pub fn go_back(&mut self, device: usize, known: Known, unsent: Ids, snapshot: &Items) {
        let forgotten = known.sent..self.log.len();
        let touches = self.log[forgotten.clone()].iter();
        let own = touches.filter(|touch| touch.device == device);
        let ids = own.flat_map(|touch| &self.changes[touch.change]);
        self.disputed.extend(ids.chain(&unsent));
        self.contradicted = true;
        self.forgotten[device] = forgotten;
        self.sent[device] = known.sent;
        self.arrived[device] = known.arrived;

        for id in unsent.into_iter().filter(|_| crate::allows(3)) {
            if let Some(item) = snapshot.get(&id) {
                let wanted = self.wanted.get(&id).map(|wanted| (id, wanted.clone()));
                let sent = Items::from([(id, item.clone())]);
                let (mut writes, _) = parts(&wanted.into_iter().collect(), &sent);
                if crate::old(3) && !writes.is_empty() {
                    writes = all_parts(id, item).into();
                }
                self.log_writes(device, id, writes);
            }
        }
    }

    /// `device` has sent everything and has everything the server knows.
    pub fn synced(&mut self, device: usize) {
        self.sent[device] = self.log.len();
        self.arrived[device] = self.sent.clone();
        self.forgotten[device] = 0..0;
    }

    /// `device` sent something that was ignored there until another user changed the rules. Its own user
    /// may have created it long ago, but for the others it is new.
    pub fn sent_new(&mut self, device: usize, id: FileId, item: &Item) {
        let since_last = &self.log[self.sent[device]..];
        let is_logged = since_last.iter().any(|touch| {
            touch.device == device && touch.is_write && touch.part == Part::Existence(id)
        });
        if !is_logged {
            self.log_writes(device, id, all_parts(id, item));
        }
    }

    fn log_writes(&mut self, device: usize, id: FileId, writes: impl IntoIterator<Item = Part>) {
        let change = self.changes.len();
        self.changes.push(Ids::from([id]));
        let touches = writes.into_iter().map(|part| Touch {
            device,
            change,
            part,
            is_write: true,
        });
        self.log.extend(touches);
    }

    /// The user of `device` wants to change `old` to `new`. False if that would contradict a
    /// change that has not arrived there yet, unless they may. Otherwise it is wanted everywhere
    /// from now on.
    ///
    /// `switched` is what this change makes ignored, or not ignored any more. For the others that is
    /// a deletion if it was synced, or a new file. `deleted` is what the server does not have any more.
    pub fn change(
        &mut self,
        device: usize,
        old: &Items,
        new: &Items,
        switched: &Ids,
        deleted: &Ids,
    ) -> bool {
        let (mut writes, mut reads) = parts(old, new);
        let switched = old.iter().filter(|(id, _)| switched.contains(id));
        writes.extend(switched.flat_map(|(&id, item)| all_parts(id, item)));
        if self.have_rules {
            let (is_rule, is_moved) = rules_and_moves(old, new);
            writes.extend(is_rule.then_some(Part::Rules));
            reads.extend(is_moved.then_some(Part::Rules));
        }
        let returning = self.returning(old, new, deleted);
        // Nobody wants the rest here: it is deleted elsewhere, or a copy that its user has not seen yet.
        let unknown = returning.iter().filter(|id| !self.wanted.contains_key(id));
        let unknown = unknown.filter(|_| crate::allows(4));
        self.disputed.extend(unknown);
        for (&id, item) in old.iter().filter(|(id, _)| returning.contains(id)) {
            writes.extend(all_parts(id, item));
            reads.push(Part::Existence(item.place.0));
        }
        let change = self.changes.len();
        let touch = |is_write| {
            move |part| Touch {
                device,
                change,
                part,
                is_write,
            }
        };
        let writes = writes.into_iter().map(touch(true));
        let touches: Vec<_> = writes.chain(reads.into_iter().map(touch(false))).collect();
        let contradicts = |(index, earlier): (usize, &Touch)| {
            let is_unknown = match earlier.device == device {
                true => self.forgotten[device].contains(&index),
                false => index >= self.arrived[device][earlier.device],
            };
            is_unknown
                && touches
                    .iter()
                    .any(|touch| touch.part == earlier.part && (touch.is_write || earlier.is_write))
        };
        let earlier = self.log.iter().enumerate().filter(|&it| contradicts(it));
        let earlier: BTreeSet<_> = earlier.map(|(_, touch)| touch.change).collect();
        let ids: BTreeSet<_> = old.keys().chain(new.keys()).copied().collect();
        let about = ids.into_iter().filter(|id| old.get(id) != new.get(id));
        let about: Ids = about.collect();
        // A conflict copy is not known yet. Another device can have made the same one.
        let copies = about.iter().filter(|id| old.contains_key(id));
        let copies = copies.filter(|id| !self.known.contains(id));
        self.disputed.extend(copies);
        let mut not_recorded = self.not_recorded.iter().flatten();
        let is_not_recorded =
            not_recorded.any(|part| touches.iter().any(|touch| touch.part == *part));
        if is_not_recorded || !earlier.is_empty() {
            if !self.may_contradict {
                return false;
            }
            self.contradicted = true;
            self.disputed.extend(&about);
            let earlier = earlier.iter().flat_map(|&change| &self.changes[change]);
            self.disputed.extend(earlier);
        }
        self.changes.push(about);
        self.log.extend(touches);
        let has_rules =
            |item: &Item| item.bytes.is_some() && RULE_FILES.contains(&&*item.place.1);
        let rules = new.iter().filter(|(_, item)| has_rules(item));
        self.rules.extend(rules.map(|(id, _)| *id));
        for (id, item) in new.iter().filter(|(_, item)| item.bytes.is_none()) {
            if let Some(old) = old.get(id).filter(|old| old.place != item.place) {
                let places = self
                    .moves
                    .entry(*id)
                    .or_default()
                    .entry(device)
                    .or_default();
                places.extend([old.place.clone(), item.place.clone()]);
            }
        }
        let edits = new.iter().filter(|&(id, item)| {
            let before = old.get(id);
            before.is_none_or(|before| before.bytes != item.bytes)
        });
        let edits = edits.map(|(id, item)| (*id, item.bytes.clone()));
        self.edits.extend(edits);
        self.record(old, new);
        let gone = self.wanted.keys();
        let gone = gone.filter(|id| old.contains_key(id) && !new.contains_key(id));
        self.deleted.extend(gone);
        for id in old.keys().filter(|id| !new.contains_key(id)) {
            self.deletions.entry(*id).or_default().insert(device);
        }
        self.wanted
            .retain(|id, _| !old.contains_key(id) || new.contains_key(id));
        for (id, new) in new {
            let old = old
                .get(id)
                .filter(|old| *old == new || !returning.contains(id));
            let Some(old) = old else {
                self.wanted.insert(*id, new.clone());
                continue;
            };
            // Only what changed here. The rest may have changed elsewhere, or be gone.
            let Some(wanted) = self.wanted.get_mut(id) else {
                if returning.contains(id) {
                    self.wanted.insert(*id, new.clone());
                }
                continue;
            };
            if old.place != new.place {
                wanted.place = new.place.clone();
            }
            if old.bytes != new.bytes {
                wanted.bytes = new.bytes.clone();
            }
        }
        self.known.extend(self.wanted.keys());
        self.returned.extend(returning);
        self.note_collisions();
        true
    }

    /// The user of `device` has deleted `id`, but what another one did in or around it brings it back. That
    /// deletion is forgotten as soon as a device knows both, so it does not count any more if the reason goes
    /// away. One by another user does, and so does a later one.
    pub fn overrule(&mut self, device: usize, id: FileId) {
        if let Some(users) = self.deletions.get_mut(&id) {
            users.remove(&device);
        }
    }

    /// Whether everybody who deleted this has lost to what others did in or around it.
    pub fn is_overruled(&self, id: FileId) -> bool {
        let users = self.deletions.get(&id);
        users.is_some_and(BTreeSet::is_empty)
    }

    /// Where the users want `id` now, as far as each of them knows.
    fn last_places(&self, id: FileId) -> impl Iterator<Item = &Place> {
        let moves = self.moves.get(&id);
        let wanted = self.wanted.get(&id).filter(|_| moves.is_none());
        let moved = moves.into_iter().flat_map(BTreeMap::values);
        moved
            .filter_map(|places| places.last())
            .chain(wanted.map(|item| &item.place))
    }

    /// All moves of the users together can put a folder into itself, although no two of them contradict each
    /// other. Then the engine has to undo one of them, no matter which. Says whether it did that with `id`,
    /// and with nothing else in that circle. Or whether that move would still close one, because another
    /// device, which does not know of this one, has undone another move.
    pub fn is_undone(&self, id: FileId, now: &Items) -> bool {
        // The device may have only some of the moves of another user, so the rest is still where it was.
        let movers = self.moves.get(&id).filter(|_| !crate::old(11));
        let on_the_way = |id: FileId| {
            let moves = self.moves.get(&id).into_iter().flatten();
            let others = moves.filter(move |(user, _)| movers.is_some_and(|it| !it.contains_key(*user)));
            others.flat_map(|(_, places)| places)
        };
        let above = |id: FileId| {
            let mut above = Ids::new();
            let mut left = vec![id];
            while let Some(id) = left.pop() {
                let places = self.last_places(id).chain(on_the_way(id));
                let parents = places.map(|place| place.0);
                left.extend(parents.filter(|&parent| above.insert(parent)));
            }
            above
        };
        let is_in = |id: FileId, (parent, name): &Place| {
            now.get(&id).is_some_and(|item| {
                let made_room = item.place.1.contains("(conflict");
                item.place.0 == *parent && (item.place.1 == *name || made_room)
            })
        };
        let circle = above(id)
            .into_iter()
            .filter(|&other| above(other).contains(&id));
        let circle: Ids = circle.collect();
        let mut others = circle.iter().filter(|&&other| other != id);
        let moves = self.moves.get(&id).into_iter().flat_map(BTreeMap::values);
        let mut before = moves.flat_map(|places| places.split_last().map_or(&[][..], |it| it.1));
        let is_only_one = circle.contains(&id)
            && others.all(|&other| self.last_places(other).any(|place| is_in(other, place)));
        let is_within = |(parent, _): &Place| {
            let mut above = iter::successors(Some(*parent), |id| Some(now.get(id)?.place.0));
            above.any(|above| above == id)
        };
        before.any(|place| is_in(id, place))
            && (is_only_one || !crate::old(2) && self.last_places(id).any(is_within))
    }

    /// Everybody has the same from now on.
    pub fn forget_deletions(&mut self) {
        self.deletions.clear();
    }

    fn note_collisions(&mut self) {
        let mut places = BTreeMap::new();
        for (id, item) in &self.wanted {
            if let Some(other) = places.insert(&item.place, *id) {
                self.collided.extend([*id, other]);
            }
        }
    }

    /// What is deleted elsewhere but still here, because something ignored is in it, and comes back
    /// if this change is synced: its user moves it or puts something in it.
    fn returning(&self, old: &Items, new: &Items, deleted: &Ids) -> Ids {
        let above = |id| iter::successors(Some(id), |id| Some(new.get(id)?.place.0));
        let is_changed = |id: &FileId| new.get(id) != old.get(id);
        let changed = new.keys().filter(|id| is_changed(id));
        let within_changed = new
            .keys()
            .filter(|&&id| above(id).any(|id| is_changed(&id)));
        let returning = changed
            .flat_map(|&id| above(id))
            .chain(within_changed.copied());
        returning
            .filter(|id| old.contains_key(id))
            .filter(|id| !self.wanted.contains_key(id) || deleted.contains(id))
            .collect()
    }

    /// Some of what is ignored on one device, or has to stay because of that, got new ids there.
    /// `on_disk` is what it has now, and `only_here` what of that the others do not have. A folder can
    /// be in `new_ids` twice: first it gets an id of its own, and then that of a new one.
    pub fn change_ids(
        &mut self,
        new_ids: &[(FileId, FileId)],
        on_disk: &Items,
        only_here: &Ids,
        server: &Server,
    ) {
        let old_id = |id| {
            let last_first = new_ids.iter().rev();
            last_first.fold(id, |id, (old, new)| if *new == id { *old } else { id })
        };
        for (_, new) in new_ids {
            let Some(item) = on_disk.get(new) else {
                continue;
            };
            let old = old_id(*new);
            if self.disputed.contains(&old) && !crate::old(7) {
                self.disputed_before.insert(*new);
            }
            // Others can have `old` as well, somewhere else.
            let (parent, name) = (old_id(item.place.0), &item.place.1);
            // It may have made room before.
            let has_collided = self.collided.contains(&old) && name.contains("(conflict");
            let made_room = !crate::old(1) && has_collided && server.had_name(old, name);
            let is_there = |wanted: &Item| {
                wanted.place.0 == parent && (wanted.place.1 == *name || made_room)
            };
            if let Some(wanted) = self.wanted.get_mut(&old).filter(|it| is_there(it)) {
                let place = server.place(old).filter(|_| self.rules.contains(&old) && wanted.bytes != item.bytes);
                match place.filter(|_| !crate::old(14)) {
                    Some(place) => wanted.place = place,
                    None => drop(self.wanted.remove(&old)),
                }
            }
            // If it was combined with a new folder of the server, that one is in there already. Or its user
            // has deleted it since or taken it out of the sync, and then both go as soon as that arrives.
            let is_known = match crate::allows(5) {
                true => self.known.contains(new),
                false => self.deleted.contains(new),
            };
            if !is_known {
                self.wanted.entry(*new).or_insert_with(|| item.clone());
            }
        }
        for (&id, item) in on_disk.iter().filter(|(id, _)| only_here.contains(id)) {
            let old_parent = old_id(item.place.0);
            let wanted = self.wanted.get_mut(&id);
            if let Some(wanted) = wanted.filter(|wanted| wanted.place.0 == old_parent) {
                wanted.place.0 = item.place.0;
            }
        }
        // Two folders may have become one.
        self.note_collisions();
    }

    /// Notes which bytes are the latest ones.
    pub fn record(&mut self, old: &Items, new: &Items) {
        let differs = |id, item: &Item, other: &Items| {
            other.get(id).is_none_or(|other| other.bytes != item.bytes)
        };
        for (_, item) in old.iter().filter(|(id, item)| differs(id, item, new)) {
            if let Some(bytes) = &item.bytes {
                self.latest.remove(bytes);
            }
        }
        for (_, item) in new.iter().filter(|(id, item)| differs(id, item, old)) {
            if let Some(bytes) = &item.bytes {
                if self.written.insert(bytes.clone()) {
                    self.latest.insert(bytes.clone());
                } else {
                    self.latest.remove(bytes);
                }
            }
        }
    }
}

/// Everything about `item`, as if it was deleted.
pub fn all_parts(id: FileId, item: &Item) -> [Part; 4] {
    let (parent, name) = item.place.clone();
    [
        Part::Existence(id),
        Part::Place(id),
        Part::Content(id),
        Part::Name(parent, name),
    ]
}

/// Whether a change can have an effect on what is ignored, and whether such a change can have an
/// effect on this one, because it moves something or deletes a folder.
fn rules_and_moves(old: &Items, new: &Items) -> (bool, bool) {
    let is_moved =
        |(id, item): (&FileId, &Item)| old.get(id).is_some_and(|before| before.place != item.place);
    let mut moved = new.iter().filter(|&(id, item)| is_moved((id, item)));
    let is_moved = moved.clone().next().is_some();
    let is_folder_moved = moved.any(|(_, item)| item.bytes.is_none());
    let has_rule_name =
        |item: &Item| item.place.1 == ".git" || RULE_FILES.contains(&&*item.place.1);
    let removed = old.iter().filter(|&(id, item)| new.get(id) != Some(item));
    let added = new.iter().filter(|&(id, item)| old.get(id) != Some(item));
    let is_rule = removed.chain(added).any(|(_, item)| has_rule_name(item));
    let mut deleted = old.iter().filter(|(id, _)| !new.contains_key(id));
    let is_folder_deleted = deleted.any(|(_, item)| item.bytes.is_none());
    (is_rule || is_folder_moved, is_moved || is_folder_deleted)
}

/// What a change writes, and what it relies on.
fn parts(old: &Items, new: &Items) -> (Vec<Part>, Vec<Part>) {
    let mut writes = Vec::new();
    let mut reads = Vec::new();
    let name = |item: &Item| Part::Name(item.place.0, item.place.1.clone());
    for (&id, item) in new.iter().filter(|&(id, item)| old.get(id) != Some(item)) {
        let before = old.get(&id);
        match before {
            None => writes.push(Part::Existence(id)),
            Some(_) => reads.push(Part::Existence(id)),
        }
        if before.is_some_and(|before| before.bytes != item.bytes) {
            writes.push(Part::Content(id));
        }
        if before.is_none_or(|before| before.place != item.place) {
            writes.extend([Part::Place(id), name(item)]);
            writes.extend(before.map(name));
            reads.push(Part::Existence(item.place.0));
            if item.bytes.is_none() {
                // If a folder above moved into this one, the two moves would form a circle.
                let above = iter::successors(Some(item.place.0), |id| Some(new.get(id)?.place.0));
                reads.extend(above.map(Part::Place));
            }
        }
    }
    let deleted = old.iter().filter(|(id, _)| !new.contains_key(id));
    writes.extend(deleted.flat_map(|(&id, item)| all_parts(id, item)));
    (writes, reads)
}
