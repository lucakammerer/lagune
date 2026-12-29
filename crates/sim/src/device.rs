use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    iter, mem,
    sync::atomic::Ordering,
};

use engine::{
    Aside, FileId, Held, IgnoreFiles, Kind, Node, Op, RULE_FILES, Rules, Said, Scan, Synced,
    Tracked, Tree,
};
use oorandom::Rand64;
use protocol::Cursor;

use crate::{
    DETOUR, Engine,
    disk::{CHOSEN_DETOUR, Disk, Entry, Item, Items},
    path,
    real::Real,
    server, trace,
};
use server::{Answer, Fault, Request, Server};

/// A device that runs the engine: it scans the disk, asks the server for changes and does what
/// the engine plans.
pub struct Device {
    engine: Engine,
    /// What the server calls it.
    pub id: usize,
    synced: Synced,
    /// The server, up to the last of `cursors`. There is one after every entry of its journal.
    remote: Tree,
    cursors: Vec<Cursor>,
    /// The server has another journal, because it was restored from a backup. This is not stored.
    is_restored: bool,
    /// Every file that was synced here when the device noticed that, with its bytes. Not if it was only out
    /// of date, see [`Device::outdated`].
    pub had: Vec<(FileId, Vec<u8>)>,
    /// The number of the last request.
    sent: u64,
    /// The disk at the last scan. The user may have changed it since.
    local: Tree,
    /// Something in `local` counted as synced, but is not any more.
    is_outdated: bool,
    /// What moved on the disk since the last scan. Other rules may match what is new in it.
    moved: BTreeSet<FileId>,
    /// What is not synced. If it is a folder, it is empty in `local`, because nobody looked into it.
    ignored: BTreeSet<FileId>,
    /// The same, with what [`Rules::said`] about it.
    by_rules: BTreeMap<FileId, Option<Said>>,
    /// The disk at the last scan, with the new names of what had to get out of the way since, and
    /// what of it must not be sent, once that is needed. Unlike `ignored` this does not ask the
    /// engine.
    scanned: Disk,
    private: Option<BTreeSet<FileId>>,
    /// What is on the disk and the same file or folder as on the server. If it was moved to where it
    /// is ignored, that ends as soon as it is deleted for the others, also if they bring it back.
    /// With the last place that both had, if there was one.
    shared: BTreeMap<FileId, Option<Place>>,
    /// What may stay ignored without a rule, because of what this device did and not its user.
    stays: BTreeMap<FileId, Stay>,
    /// Where something was before it took the place of another one of these. Until the next plan, what is new
    /// there counts as the same file, saved anew.
    stays_before: Vec<(FileId, Stay)>,
    /// Where the last plan wanted to move what is ignored to make room. If it is in its old place, the engine
    /// does not know whether it has been there, so what is new there may be the same file, saved anew. If it is
    /// there, the engine does not know whether its user was faster.
    making_room: Vec<Place>,
    /// What a conflict keeps here, with a new name or as a copy, or what is in the last place of
    /// something shared, and where. No rule applies to it until its user takes it away from there. The
    /// engine only sees that when it merges, so until then there can be more than one place.
    exempt: BTreeMap<FileId, Vec<Place>>,
    /// Folders that got another id, the old one first.
    pub new_ids: Vec<(FileId, FileId)>,
    /// Deleted folders that come back because of what is new in them. The reason may be gone before
    /// they do.
    pub returning: Vec<FileId>,
    /// What its user deleted, but that comes back because others moved a folder that it was in, or because of
    /// what they did in it.
    pub overruled: Vec<FileId>,
    /// The same if others deleted it, because of what its user did.
    pub revived: Vec<FileId>,
    /// What others have just created with an id that something else here may have, and what this device has
    /// deleted. If something here still has such an id, it gets a new one before the next plan. Stored
    /// together with `remote`.
    others: BTreeSet<FileId>,
    /// What it asked the server to delete since the last answer. This is stored.
    unanswered: Vec<FileId>,
    /// How many new ids this device made.
    next_id: u128,
    /// What is left to get out of the way before anything is planned.
    asides: VecDeque<Aside>,
    /// What could not get out of the way. The plan does without that.
    held: Held,
    /// What is left of the plans for both sides.
    downloads: VecDeque<Op>,
    uploads: VecDeque<Op>,
    /// Something in this plan was not possible on the disk, so what relies on it is not either. It
    /// comes back with the next plan.
    left_out: bool,
    /// The same for the server.
    not_sent: bool,
    /// What of that waits for a download.
    waiting: Vec<Op>,
    /// What it created on the disk just before it was killed.
    pub not_recorded: Option<FileId>,
    /// What it had just moved then, and from where. If its user moves it back before the device starts again,
    /// that looks as if it had never been moved.
    moved_from: Option<(FileId, Place)>,
    /// The same disk as a real folder, if there is one.
    pub real: Option<Real>,
    /// Its computer went back since the last pause.
    pub went_back: bool,
    /// There is no space on the disk until this changes.
    pub is_full: bool,
}

type Place = (FileId, String);

/// Something ignored that made room for something else, or whose rules another device changed.
#[derive(Clone)]
pub struct Stay {
    /// Where it is. If the user moves it, only the rules count again.
    place: Place,
    /// What this device last left on the disk of [`rules_for`] it. `None` if it made room, because then
    /// that does not matter.
    rules: Option<RulesFor>,
    /// It made room, or was about to. Then it stays ignored also after a rule matched it again.
    has_made_room: bool,
    /// It must not be sent. Not any more if its user changed the rules for it or moved it, but it is no
    /// mistake if it still stays.
    must_stay: bool,
}

type RulesFor = Vec<(String, Vec<u8>)>;

/// The path of `id`, and the path and the bytes of everything that says whether it is ignored. `None` if
/// it is not there.
fn rules_for(id: FileId, disk: &Disk) -> Option<RulesFor> {
    let (path, _) = disk.iter().find(|(_, entry)| entry.id == id)?;
    let mut rules = vec![(path.to_string(), Vec::new())];
    let mut rest = path;
    while !rest.is_empty() {
        rest = rest.rsplit_once('/').map_or("", |(folder, _)| folder);
        let within = match rest {
            "" => String::new(),
            _ => format!("{rest}/"),
        };
        for name in RULE_FILES.into_iter().chain([".git", ".git/index"]) {
            let path = format!("{within}{name}");
            if let Some(entry) = disk.get(&path) {
                rules.push((path, entry.bytes.clone().unwrap_or_default()));
            }
        }
    }
    Some(rules)
}

impl Device {
    pub fn new(id: usize, engine: Engine) -> Self {
        Self {
            engine,
            id,
            synced: Synced::default(),
            remote: Tree::default(),
            cursors: Vec::new(),
            is_restored: false,
            had: Vec::new(),
            sent: 0,
            local: Tree::default(),
            is_outdated: false,
            moved: BTreeSet::new(),
            ignored: BTreeSet::new(),
            by_rules: BTreeMap::new(),
            scanned: Disk::default(),
            private: None,
            shared: BTreeMap::new(),
            stays: BTreeMap::new(),
            stays_before: Vec::new(),
            making_room: Vec::new(),
            exempt: BTreeMap::new(),
            new_ids: Vec::new(),
            returning: Vec::new(),
            overruled: Vec::new(),
            revived: Vec::new(),
            others: BTreeSet::new(),
            unanswered: Vec::new(),
            next_id: 0,
            asides: VecDeque::new(),
            held: Held::default(),
            downloads: VecDeque::new(),
            uploads: VecDeque::new(),
            left_out: false,
            not_sent: false,
            waiting: Vec::new(),
            not_recorded: None,
            moved_from: None,
            real: None,
            went_back: false,
            is_full: false,
        }
    }

    pub fn show(&self) -> String {
        let records = self.synced.changes_since(&Synced::default()).into_iter();
        let records = records.map(|id| format!("{id:?} {:?}", self.synced.record(id)));
        let records = records.collect::<Vec<_>>().join("\n            ");
        let nothing = [
            ", name: None",
            ", undone: None",
            ", has_left: false",
            ", new_name: None",
            ", exception: None",
            ", aside: None",
            ", is_expected: false",
        ];
        let records = nothing
            .iter()
            .fold(records, |records, nothing| records.replace(nothing, ""));
        let stays = self.all_stays();
        let stays = stays.map(|(id, stay)| format!("{id:?} {:?} {}", stay.place, stay.must_stay));
        let stays = stays.collect::<Vec<_>>().join(", ");
        format!(
            "cursor {}\n            {records}\n            stays {stays}\n            shared {:?}\n            exempt {:?}",
            self.cursors.len(),
            self.shared,
            self.exempt
        )
    }

    /// What it has stored, for a process that starts later, after a new login with the number `id`.
    pub fn stored(&self, id: usize) -> Self {
        Self {
            synced: self.synced.clone(),
            remote: self.remote.clone(),
            cursors: self.cursors.clone(),
            shared: self.shared.clone(),
            stays: self.stays.clone(),
            stays_before: self.stays_before.clone(),
            making_room: self.making_room.clone(),
            exempt: self.exempt.clone(),
            others: self.others.clone(),
            unanswered: self.unanswered.clone(),
            ..Self::new(id, self.engine)
        }
    }

    pub fn scan(&mut self, disk: &Disk) -> Result<(), String> {
        self.local = Tree::default();
        self.is_outdated = false;
        self.moved.clear();
        self.ignored.clear();
        self.by_rules.clear();
        let decides = |name: &str| name == ".git" || RULE_FILES.contains(&name);
        let mut names = disk.iter().filter_map(|(path, _)| path.rsplit('/').next());
        if self.stays.is_empty() && !names.any(decides) {
            self.private = Some(BTreeSet::new());
        } else {
            self.scanned = disk.clone();
            self.private = None;
        }
        self.forget_plans();
        let scan = Scan::new(&self.synced, &self.remote);
        let rules = Rules::new(ignore_files("", disk)?);
        let mut folders = BTreeMap::from([("", (FileId::ROOT, rules))]);
        for (path, entry) in disk.iter() {
            let (parent, name) = path.rsplit_once('/').unwrap_or(("", path));
            let Some((parent, rules)) = folders.get(parent) else {
                continue; // It is in an ignored folder.
            };
            let (id, parent) = (entry.id, *parent);
            let create = Op::Create {
                id,
                parent,
                name: name.into(),
                kind: server::kind(entry.bytes.as_deref()),
            };
            self.local
                .apply(&create)
                .map_err(|error| format!("engine refused {path:?} from the disk: {error:?}"))?;
            let is_folder = entry.bytes.is_none();
            if (self.engine.is_ignored)(&scan, &self.remote, rules, id, parent, name, is_folder) {
                self.ignored.insert(id);
                self.by_rules.insert(id, rules.said(name, is_folder));
            } else if is_folder {
                let rules = rules.enter(name, ignore_files(path, disk)?);
                folders.insert(path, (id, rules));
            }
        }
        if !self.stays.is_empty() || !self.making_room.is_empty() {
            let items = disk.items();
            self.note_replaced_stays(&items);
            for (id, stay) in self.all_stays_mut() {
                stay.must_stay &= items.get(&id).is_some_and(|item| item.place == stay.place);
            }
            self.note_rules(disk, true);
        }
        self.exempt_replacements();
        if let Some(real) = &mut self.real {
            real.scan(disk, &self.synced, &self.remote, &self.local, &self.ignored)?;
        }
        trace::log(|| format!("    {} scans, ignored {:?}", self.id, self.ignored));
        Ok(())
    }

    /// What takes the place of something that stays ignored does so too, also if the folder was made
    /// again. Nobody looks into an ignored folder, so one that its user moved in there may count as
    /// deleted, and what has its place as the same one made again.
    fn note_replaced_stays(&mut self, items: &Items) {
        let ids = items.iter().map(|(id, item)| (&item.place, *id));
        let ids: BTreeMap<_, _> = ids.collect();
        // The first folder above that is still there, and the names from there on.
        let last_place = |mut id: FileId, is_there: &dyn Fn(FileId) -> bool| {
            let mut names = Vec::new();
            while id != FileId::ROOT && !is_there(id) {
                // A deleted folder that is only left because of what is ignored in it can have made room.
                let is_deleted = self.remote.get(id).is_none();
                let new_places = self.exempt.get(&id).filter(|_| is_deleted);
                let last = match new_places.and_then(|places| places.last()) {
                    Some(place) => place,
                    None => self.shared.get(&id)?.as_ref()?,
                };
                let (parent, name) = last;
                names.push(name.clone());
                if names.len() > self.shared.len() + self.exempt.len() {
                    return None; // They form a circle.
                }
                id = *parent;
            }
            Some((id, names.into_iter().rev()))
        };
        let folder_now = |id| {
            let (above, mut names) = last_place(id, &|id| items.contains_key(&id))?;
            names.try_fold(above, |folder, name| ids.get(&(folder, name)).copied())
        };
        let folder_seen = |id| {
            let (above, mut names) = last_place(id, &|id| self.local.get(id).is_some())?;
            names.try_fold(above, |folder, name| {
                let new = self.local.at(folder, &name);
                new.filter(|id| !self.shared.contains_key(id))
            })
        };
        let mut new = Vec::new();
        for (id, stay) in self.all_stays() {
            let old_parent = stay.place.0;
            let parents = BTreeSet::from([folder_now(old_parent), folder_seen(old_parent)]);
            for parent in parents.into_iter().flatten() {
                let place = (parent, stay.place.1.clone());
                // That can be itself, if its user has taken it out and put it back in the new folder.
                let is_new = |other: &&FileId| {
                    **other != id || parent != old_parent && crate::allows(7)
                };
                if let Some(&other) = ids.get(&place).filter(is_new) {
                    let stay = Stay {
                        place,
                        // After a kill, nobody knows whether it is the same folder.
                        must_stay: stay.must_stay && parent == old_parent,
                        ..stay.clone()
                    };
                    new.push((other, stay));
                }
            }
        }
        for place in &self.making_room {
            // That can be itself: its user may have given it this name before the device did.
            if let Some(&other) = ids.get(place) {
                let stay = Stay {
                    place: place.clone(),
                    rules: None,
                    has_made_room: true,
                    must_stay: false,
                };
                new.push((other, stay));
            }
        }
        for (id, stay) in new {
            let old = self.stays.get_mut(&id);
            if let Some(old) = old.filter(|old| old.place == stay.place) {
                old.has_made_room |= stay.has_made_room;
            }
            let is_in = |old: &Stay| items.get(&id).is_some_and(|item| item.place == old.place);
            // It can have left the place of another one.
            if !self.shared.contains_key(&id) && !self.stays.get(&id).is_some_and(is_in) {
                let before = self.stays.insert(id, stay);
                self.stays_before.extend(before.map(|stay| (id, stay)));
            }
        }
    }

    /// Notes the rules that are on the disk now. If its user changed those for something since the last
    /// time, it need not stay any more. Nothing that others do ends that.
    fn note_rules(&mut self, disk: &Disk, is_by_user: bool) {
        for (id, stay) in self.all_stays_mut() {
            if let Some(old) = &mut stay.rules
                && let Some(rules) = rules_for(id, disk)
            {
                stay.must_stay &= !is_by_user || *old == rules;
                *old = rules;
            }
        }
    }

    fn all_stays(&self) -> impl Iterator<Item = (FileId, &Stay)> {
        let before = self.stays_before.iter().map(|(id, stay)| (*id, stay));
        self.stays
            .iter()
            .map(|(id, stay)| (*id, stay))
            .chain(before)
    }

    fn all_stays_mut(&mut self) -> impl Iterator<Item = (FileId, &mut Stay)> {
        let before = self.stays_before.iter_mut().map(|(id, stay)| (*id, stay));
        let stays = self.stays.iter_mut().map(|(id, stay)| (*id, stay));
        stays.chain(before)
    }

    /// What the rules on `disk` leave out, and everything in it. `is_synced` says what they do not
    /// apply to, because it was synced before, and `stays` what is left out without them.
    pub fn ignored_on(
        &self,
        disk: &Disk,
        is_synced: impl Fn(FileId, &Place) -> bool,
        stays: impl Fn(FileId, &Place) -> bool,
    ) -> Result<BTreeSet<FileId>, String> {
        let mut left_out = BTreeSet::new();
        let rules = Rules::new(ignore_files("", disk)?);
        let mut folders = BTreeMap::from([("", (FileId::ROOT, Some(rules)))]);
        for (path, entry) in disk.iter() {
            let (parent, name) = path.rsplit_once('/').unwrap_or(("", path));
            let (id, is_folder) = (entry.id, entry.bytes.is_none());
            let (parent, rules) = &folders[parent];
            let place = (*parent, name.to_string());
            let rules = rules.as_ref().filter(|rules| {
                let is_left_out = rules.is_ignored(name, is_folder) || stays(id, &place);
                name != ".git" && (!is_left_out || is_synced(id, &place))
            });
            if rules.is_none() {
                left_out.insert(id);
            }
            if is_folder {
                let files = ignore_files(path, disk)?;
                let rules = rules.map(|rules| rules.enter(name, files));
                folders.insert(path, (id, rules));
            }
        }
        Ok(left_out)
    }

    /// What may be ignored. If another device changed the rules, what they matched may stay so.
    pub fn may_ignore(&self, disk: &Disk, server: &Server) -> Result<BTreeSet<FileId>, String> {
        self.ignored_on(disk, |id, _| server.has(id), |_, place| self.stays(place))
    }

    /// Whether `id` was synced and is still on the disk, but only as a folder with something ignored.
    pub fn has_left_folder(&self, id: FileId) -> bool {
        let node = self.local.get(id);
        node.is_some_and(|node| node.kind == Kind::Folder)
            && self.synced.get(id).is_some()
            && self.remote.get(id).is_none()
            && !self.ignored.contains(&id)
    }

    /// Whether `id` was synced last when it was in this place.
    pub fn has_synced(&self, id: FileId, place: &Place) -> bool {
        let node = self.synced.get(id);
        node.is_some_and(|node| (node.parent, &node.name) == (place.0, &place.1))
    }

    /// Whether `id` was synced last, in whatever place.
    pub fn is_synced(&self, id: FileId) -> bool {
        self.synced.get(id).is_some()
    }

    /// Where the server has `id`, as far as it knows.
    pub fn last_seen(&self, id: FileId) -> Option<Place> {
        self.remote.get(id).map(place)
    }

    /// Whether it knows that the server has `id`.
    pub fn knows(&self, id: FileId) -> bool {
        self.remote.get(id).is_some()
    }

    /// What is new here, but the server has something else in its place that never was there on this disk.
    /// So it has to make room. If its user has replaced what was there, it has not.
    pub fn in_the_way(&self, disk: &Disk) -> impl Iterator<Item = FileId> {
        let items = disk.items().into_iter();
        let in_the_way = items.filter(move |(id, item)| {
            let other = self.remote.at(item.place.0, &item.place.1);
            let is_taken = other.is_some_and(|other| !self.has_synced(other, &item.place));
            is_taken && self.remote.get(*id).is_none()
        });
        in_the_way.map(|(id, _)| id)
    }

    /// Whether both sides had exactly this when it was synced last.
    pub fn is_sent(&self, id: FileId, item: &Item) -> bool {
        let kind = server::kind(item.bytes.as_deref());
        self.has_synced(id, &item.place) && self.synced.get(id).is_some_and(|it| it.kind == kind)
    }

    /// Whether its user has replaced or deleted this version since it was synced last, and the device has
    /// not sent that yet.
    pub fn has_replaced(&self, id: FileId, bytes: &[u8], disk: &Disk) -> bool {
        let kind = server::kind(Some(bytes));
        let is_synced = self.synced.get(id).is_some_and(|node| node.kind == kind);
        let is_same = |entry: &Entry| entry.id == id && entry.bytes.as_deref() == Some(bytes);
        is_synced && !disk.iter().any(|(_, entry)| is_same(entry))
    }

    /// Whether something may stay ignored in this place without a rule. Many programs save by replacing
    /// a file with a new one, so it does not matter which one that is.
    pub fn stays(&self, place: &Place) -> bool {
        self.all_stays().any(|(_, stay)| stay.place == *place)
    }

    /// What must be ignored. That does not go for what is `shared` or `exempt`.
    fn must_ignore(&self) -> Result<BTreeSet<FileId>, String> {
        let stays = |id, place: &_| {
            let stay = self.stays.get(&id);
            stay.is_some_and(|stay| stay.place == *place && stay.must_stay)
        };
        let is_synced = |id, place: &Place| {
            let exempt = self.exempt.get(&id);
            exempt.is_some_and(|it| it.contains(place)) || self.shared.contains_key(&id)
        };
        self.ignored_on(&self.scanned, is_synced, stays)
    }

    fn find_private(&mut self) -> Result<(), String> {
        if self.private.is_none() {
            self.private = Some(self.must_ignore()?);
        }
        Ok(())
    }

    /// Notes what may stay ignored because others have changed rules in a folder above, or have moved
    /// one, and this device does not have that yet. If its user changes the rules before that, nobody can
    /// tell who did it. Once it has everything and a rule matches, only its user can change that.
    fn note_stays(&mut self, disk: &Disk) {
        let is_on_its_way = |id: FileId| {
            let (new, here) = (self.remote.get(id), self.local.get(id));
            // Others can have moved it back meanwhile.
            let is_on_detour = here.is_some_and(|node| node.name.starts_with(DETOUR));
            (new != self.synced.get(id) || is_on_detour) && new != here
        };
        let changed = self.remote.iter().chain(self.local.iter());
        let changed = changed.filter(|(id, _)| is_on_its_way(*id));
        let folders = changed.flat_map(|(id, node)| {
            let has_rules = RULE_FILES.contains(&&*node.name);
            let is_folder = node.kind == Kind::Folder;
            [has_rules.then_some(node.parent), is_folder.then_some(id)]
        });
        let changed: BTreeSet<_> = folders.flatten().collect();
        for &id in &self.ignored {
            let Some(node) = self.local.get(id) else {
                continue;
            };
            let above = |id: &FileId| Some(self.local.get(*id)?.parent);
            let mut folders = iter::successors(Some(node.parent), above);
            let here = place(node);
            let old = self.stays.get(&id).filter(|old| old.place == here);
            let has_made_room = old.is_some_and(|old| old.has_made_room);
            if !folders.any(|id| changed.contains(&id)) {
                let is_matched = self.by_rules.get(&id) == Some(&None);
                if old.is_some() && is_matched && !has_made_room {
                    self.stays.remove(&id);
                }
                self.stays_before.retain(|(other, stay)| {
                    let is_same = *other == id && stay.place == here;
                    !is_matched || !is_same || stay.has_made_room
                });
            } else if old.is_none_or(|old| !old.must_stay) {
                let stay = Stay {
                    place: here.clone(),
                    // Its user may have deleted it since the scan. What takes its place may stay too.
                    rules: Some(rules_for(id, disk).unwrap_or_default()),
                    has_made_room,
                    must_stay: false,
                };
                // Its old place can be in a folder where nobody looks.
                let before = self.stays.insert(id, stay);
                let before = before.filter(|stay| stay.place != here);
                self.stays_before.extend(before.map(|stay| (id, stay)));
            }
        }
    }

    /// Notes what may stay ignored in a folder that has to make room, or must do so once it has.
    fn note_stays_within(&mut self, aside: &Aside, is_done: bool) {
        let is_folder = self.local.get(aside.id).map(|node| node.kind) == Some(Kind::Folder);
        if !is_folder || !matches!(aside.op, Op::Move { .. }) {
            return;
        }
        for &id in &self.ignored {
            let above = |id: &FileId| Some(self.local.get(*id)?.parent);
            if iter::successors(above(&id), above).any(|id| id == aside.id)
                && let Some(node) = self.local.get(id)
            {
                if !is_done && let Some(old) = self.stays.get_mut(&id) {
                    old.has_made_room = true;
                    continue;
                }
                let stay = Stay {
                    place: place(node),
                    rules: None,
                    has_made_room: true,
                    must_stay: is_done,
                };
                self.stays.insert(id, stay);
            }
        }
    }

    /// This device changed the disk `before` for others. Whatever was ignored because some rule matched
    /// it there, and none matches now, must stay ignored.
    fn note_lost_rules(&mut self, before: &Disk, now: &Disk) -> Result<(), String> {
        let matched = |disk| self.ignored_on(disk, |_, _| false, |_, _| false);
        let lost = &matched(before)? - &matched(now)?;
        for id in lost.intersection(&self.ignored) {
            // If its user has just moved a folder above, the device never saw it ignored there.
            let entry = now.get(&path(&self.local, *id));
            let is_known = entry.is_some_and(|entry| entry.id == *id);
            if let Some(stay) = self.stays.get_mut(id).filter(|_| is_known) {
                stay.must_stay |= stay.rules.is_some();
            }
        }
        self.note_rules(now, false);
        Ok(())
    }

    /// The user moved something to where it is ignored, but others still have `id`, or have it back.
    /// What is here is something else from now on.
    pub fn give_new_id(&mut self, id: FileId, disk: &mut Disk) {
        self.next_id += 1;
        // Real ids are random. If these followed each other, a copy of one could pass for one of another,
        // see `copy` in the engine.
        let new = FileId((self.id as u128 + 1) << 64 | self.next_id << 40);
        trace::log(|| format!("    {id:?} gets the new id {new:?}"));
        if disk.change_id(id, new) {
            if let Some(real) = &mut self.real {
                real.change_id(id, new);
            }
            self.new_ids.push((id, new));
            if engine::makes(51) {
                let path = disk.iter().find(|(_, entry)| entry.id == new);
                let path = path.map(|(path, _)| path.to_string());
                let path = path.filter(|path| !path.contains("(conflict"));
                if let Some(path) = path
                    && disk.get(&format!("{path} (conflict)")).is_none()
                {
                    disk.relocate(&path, &format!("{path} (conflict)"));
                }
            }
            self.synced.separate(id, new);
            if let Some(stay) = self.stays.remove(&id) {
                self.stays.insert(new, stay);
            }
            let before = self.stays_before.iter_mut();
            before
                .filter(|(it, _)| *it == id)
                .for_each(|(it, _)| *it = new);
            // What is in a folder is still in the same one.
            let exempt = self.exempt.values_mut().flatten();
            let before = self.stays_before.iter_mut().map(|(_, stay)| stay);
            let stays = self.stays.values_mut().chain(before);
            let places = stays.map(|stay| &mut stay.place).chain(exempt);
            let places = places.chain(&mut self.making_room);
            for (parent, _) in places.filter(|(parent, _)| *parent == id) {
                *parent = new;
            }
        }
        // What gets `id` now is not what the last scan saw.
        self.scanned.change_id(id, new);
        if let Some(private) = &mut self.private
            && private.remove(&id)
        {
            private.insert(new);
        }
    }

    /// The process was killed and starts again. `synced`, `remote`, `cursors` and `sent` were stored.
    ///
    /// The last change of the disk may not be in `synced`. The engine notices that both sides are
    /// alike, but only until the user changes that file, so it has to look at once. The first scan
    /// did not know that yet, so it can take something new for a new version of what was moved away.
    pub fn restart(&mut self, disk: &mut Disk) -> Result<(), String> {
        self.restart_halfway(disk)?;
        self.scan(disk)
    }

    /// Stops when `merge` has changed what is stored, but nothing else is done.
    pub fn restart_halfway(&mut self, disk: &mut Disk) -> Result<(), String> {
        self.is_restored = false;
        self.scan(disk)?;
        trace::log(|| format!("    {} restarts", self.id));
        self.synced.restarted(&self.remote, &self.local);
        if let Some((id, old)) = self.moved_from.take()
            && self.local.get(id).map(place).as_ref() == Some(&old)
        {
            self.shared.insert(id, Some(old));
        }
        self.plan(disk)
    }

    /// Makes a plan if there is none, but does nothing of it.
    pub fn prepare(&mut self, disk: &mut Disk) -> Result<(), String> {
        if self.asides.is_empty() && self.downloads.is_empty() && self.uploads.is_empty() {
            self.forget_plans();
            self.plan(disk)?;
        }
        Ok(())
    }

    fn plan(&mut self, disk: &mut Disk) -> Result<(), String> {
        let shared = |this: &Self| -> Vec<FileId> {
            let ignored = this.ignored.iter().copied();
            ignored
                .filter(|&id| this.remote.get(id).is_some())
                .collect()
        };
        let mut others = mem::take(&mut self.others);
        if !others.is_empty() {
            let on_disk: BTreeSet<_> = disk.iter().map(|(_, entry)| entry.id).collect();
            others.retain(|id| on_disk.contains(id));
        }
        if self.is_outdated || !others.is_empty() || !shared(self).is_empty() {
            // It was sent before there was a rule, but the answer came after the scan. Or others
            // brought back what its user had moved to where it is ignored. Or its user moved it on
            // from there before the device knew that it was deleted.
            for id in others {
                self.give_new_id(id, disk);
            }
            self.scan(disk)?;
            for id in shared(self) {
                let name = self.local.get(id).map(|node| &*node.name);
                if name != Some(".git") && self.shared.contains_key(&id) {
                    return Err(format!("a rule deletes {name:?}, which is synced"));
                }
                self.give_new_id(id, disk);
            }
            self.scan(disk)?;
        }
        self.left_out = false;
        self.not_sent = false;
        self.waiting.clear();
        self.note_returning();
        let before = self.synced.clone();
        let (synced, local, ignored) = (&mut self.synced, &self.local, &self.ignored);
        engine::PAUSED.store(!self.went_back, Ordering::Relaxed);
        match (self.engine.merge)(synced, &self.remote, local, ignored, &self.held) {
            Ok(merged) => {
                let on_disk = (self.engine.with_ignored)(synced, &merged, local, ignored);
                self.downloads = (self.engine.plan)(local, &on_disk).into();
                self.uploads = (self.engine.plan)(&self.remote, &merged).into();
            }
            Err(asides) => self.asides = asides.into(),
        }
        if engine::makes(40) || engine::makes(41) {
            // Deletes what it does not know instead of getting it, once.
            let has_moved = |id: FileId| {
                let mut uploads = self.uploads.iter();
                uploads.any(|op| op.id() == id && matches!(op, Op::Move { .. }))
            };
            let wrong = self.downloads.iter().position(|op| match op {
                Op::Create { parent, .. } => {
                    op.content().is_some() && (engine::makes(40) || has_moved(*parent))
                }
                _ => false,
            });
            if let Some(op) = wrong.and_then(|index| self.downloads.remove(index)) {
                self.uploads.push_front(Op::Delete { id: op.id() });
                self.went_back = false;
            }
        }
        let mut forgotten = synced.forgotten_since(&before, local, ignored);
        let on_disk: BTreeSet<_> = disk.iter().map(|(_, entry)| entry.id).collect();
        forgotten.retain(|id| self.engine.gives_new_ids && on_disk.contains(id));
        if !forgotten.is_empty() {
            *synced = before;
            synced.note_local(&self.remote, local, ignored);
        }
        let gives_new_id = self.asides.iter().any(Aside::gives_new_id);
        if !gives_new_id {
            (self.engine.keep_ignored)(synced, &self.remote, local, &self.by_rules, &self.held);
        }
        if !forgotten.is_empty() {
            for id in forgotten {
                self.give_new_id(id, disk);
            }
            self.scan(disk)?;
            return self.plan(disk);
        }
        trace::log(|| {
            let join = |ops: Vec<String>| ops.join("\n            ");
            let show = |ops: &VecDeque<Op>| join(ops.iter().map(|op| format!("{op:?}")).collect());
            let asides = self.asides.iter().map(|aside| format!("{aside:?}"));
            format!(
                "    {} plans, held {:?}\n        remote {}\n        local {}\n        asides {}\n        downloads {}\n        uploads {}",
                self.id,
                self.held,
                server::show(&self.remote),
                server::show(&self.local),
                join(asides.collect()),
                show(&self.downloads),
                show(&self.uploads)
            )
        });
        let asides = self.asides.iter().filter(|it| ignored.contains(&it.id));
        let making_room = asides.filter_map(|aside| match &aside.op {
            Op::Move { parent, name, .. } => Some((*parent, name.clone())),
            _ => None,
        });
        self.making_room = making_room.collect();
        let created = self.asides.iter().map(|aside| &aside.op);
        let created = created.chain(&self.downloads);
        let created = created.filter(|op| matches!(op, Op::Create { .. }));
        let created: BTreeSet<_> = created.map(Op::id).collect();
        // Its user can have deleted that since the last scan.
        let entries = disk.iter().chain(self.scanned.iter());
        let ids = entries.map(|(_, entry)| entry.id);
        let taken: BTreeSet<_> = ids.filter(|id| created.contains(id)).collect();
        for id in taken {
            self.give_new_id(id, disk);
        }
        self.update_shared()?;
        let taken: BTreeSet<_> = self.local.iter().map(|(_, node)| place(node)).collect();
        // Nobody looks into an ignored folder, so what is in this place there may be a new version.
        let is_hidden = |id| {
            let is_seen = self.local.get(id).is_some() && !self.ignored.contains(&id);
            id != FileId::ROOT && !is_seen
        };
        let may_stay = |id, stay: &Stay| match self.local.get(id) {
            Some(node) => place(node) == stay.place || is_hidden(stay.place.0),
            // Something else is there now.
            None => !taken.contains(&stay.place),
        };
        self.stays.retain(|&id, stay| may_stay(id, stay));
        self.stays_before.retain(|(id, stay)| may_stay(*id, stay));
        for aside in self.asides.clone() {
            self.note_stays_within(&aside, false);
        }
        // The next plan is made for the same.
        if !gives_new_id {
            self.note_stays(disk);
        }
        Ok(())
    }

    /// Many programs save by replacing a file with a new one. As soon as the old one is deleted,
    /// nothing else knows its place. The same goes for what is in a folder that was made again.
    fn exempt_replacements(&mut self) {
        // Several can have the same one: where one went away, the next one came, and neither side has
        // heard of both yet.
        let mut places: BTreeMap<Place, Vec<FileId>> = BTreeMap::new();
        for (id, place) in &self.shared {
            if let Some(place) = place {
                places.entry(place.clone()).or_default().push(*id);
            }
        }
        // Whether something was in the place of `id` before.
        let has_replaced = |id: FileId| {
            let mut above = id;
            let mut names = Vec::new();
            while above != FileId::ROOT && !self.shared.contains_key(&above) {
                let Some(node) = self.local.get(above) else {
                    return false;
                };
                names.push(node.name.clone());
                above = node.parent;
            }
            let mut old = vec![above];
            for name in names.into_iter().rev() {
                // A deleted folder has no place any more.
                old.retain(|&id| id == above || self.remote.get(id).is_some());
                let there = old.iter().filter_map(|&id| places.get(&(id, name.clone())));
                old = there.flatten().copied().collect();
            }
            !old.is_empty()
        };
        let new = self.local.iter().filter(|(id, _)| {
            let is_shared = self.shared.contains_key(id);
            !is_shared && !self.ignored.contains(id)
        });
        let new = new.map(|(id, node)| (id, place(node)));
        let is_replacement =
            |(id, place): &(FileId, Place)| places.contains_key(place) || has_replaced(*id);
        let new: Vec<_> = new.filter(is_replacement).collect();
        for (id, place) in new {
            self.exempt.entry(id).or_default().push(place);
        }
    }

    /// What was deleted on one side is new again on the other one, and only the conflict keeps it.
    /// When both have it, it is the same again.
    fn update_shared(&mut self) -> Result<(), String> {
        self.exempt_replacements();
        let mut forgotten: BTreeSet<_> = self.shared.keys().copied().collect();
        forgotten.retain(|&id| self.synced.get(id).is_none());
        for id in &forgotten - &self.ignored {
            if let Some(node) = self.local.get(id) {
                self.exempt.entry(id).or_default().push(place(node));
            }
        }
        self.shared.retain(|id, _| !forgotten.contains(id));
        self.exempt.retain(|&id, places| {
            let node = self.local.get(id);
            places.retain(|old| {
                node.is_some_and(|node| node.name.starts_with(DETOUR) || place(node) == *old)
            });
            !places.is_empty()
        });
        self.find_private()?;
        let is_private = |id| self.private.as_ref().is_some_and(|it| it.contains(&id));
        for (id, node) in self.local.iter() {
            if let Some(remote) = self.remote.get(id)
                && !self.ignored.contains(&id)
                && !is_private(id)
            {
                let last = self.shared.entry(id).or_default();
                if place(remote) == place(node) {
                    *last = Some(place(node));
                }
            }
        }
        Ok(())
    }

    /// Notes which folders one side deleted without knowing what is new in them on the other side.
    fn note_returning(&mut self) {
        let was_synced = |id| self.synced.get(id).is_some();
        let on_disk = self.local.iter();
        let on_disk = on_disk.filter(|(id, _)| !self.ignored.contains(id));
        let both = self.remote.iter().chain(on_disk);
        let new = both.filter(|&(id, _)| !was_synced(id));
        let is_deleted = |&id: &FileId| {
            let is_gone = self.local.get(id).is_none() || self.ignored.contains(&id);
            was_synced(id) && (is_gone || self.remote.get(id).is_none())
        };
        let folders = new.map(|(_, new)| new.parent);
        let returning: Vec<_> = folders.filter(is_deleted).collect();
        self.returning.extend(returning);

        // The engine forgets these deletions as soon as it merges.
        let here = |id| self.local.get(id).filter(|_| !self.ignored.contains(&id));
        let there = |id| self.remote.get(id);
        let overruled = self.kept(&self.remote, &there, &here, &|_| true);
        // If both have moved something, it goes to where the server has it. So it is no reason here. After a
        // move that was undone, only `shared` still has the old place.
        let counts = |id| {
            let is_old = |new: &Node| {
                let shared = self.shared.get(&id).and_then(Option::as_ref);
                let synced = self.synced.get(id).map(place);
                shared == Some(&place(new)) || synced == Some(place(new))
            };
            there(id).is_none_or(is_old)
        };
        let revived = self.kept(&self.local, &here, &there, &counts);
        self.overruled.extend(overruled);
        self.revived.extend(revived);
    }

    /// What only the `other` side has deleted, but that comes back because of this `side`: folders in which it has
    /// changed something that `counts`, and everything in a folder that it has moved. All of it is in `tree`.
    fn kept<'a>(
        &self,
        tree: &Tree,
        side: &dyn Fn(FileId) -> Option<&'a Node>,
        other: &dyn Fn(FileId) -> Option<&'a Node>,
        counts: &dyn Fn(FileId) -> bool,
    ) -> Vec<FileId> {
        let is_moved = |id: FileId, new: &Node| {
            let is_new = |old: &Node| {
                let has_name = new.name.starts_with(DETOUR) && new.name != CHOSEN_DETOUR;
                let is_on_detour = old.parent == new.parent && has_name;
                place(old) != place(new) && !is_on_detour
            };
            self.synced.get(id).is_some_and(is_new)
        };
        let is_changed = |id: FileId, new: &Node| {
            // What the other side has moved out of there needs no folder any more.
            let is_edited = |old: &Node| old.kind != new.kind && other(id).is_none();
            is_moved(id, new) || self.synced.get(id).is_none_or(is_edited)
        };
        let is_deleted = |id: &FileId| self.synced.get(*id).is_some() && other(*id).is_none();
        // The deleted folders around it, from the inner to the outer one.
        let around = |node: &Node| {
            let above = |id: &FileId| Some(side(*id)?.parent);
            iter::successors(Some(node.parent), above).take_while(is_deleted)
        };
        let nodes = || tree.iter().filter_map(|(id, _)| Some((id, side(id)?)));
        let changed = nodes().filter(|(id, new)| is_changed(*id, new) && counts(*id));
        let folders = changed.flat_map(|(_, new)| around(new));
        let inside = nodes().filter(|(id, node)| {
            let is_in_moved = |id| side(id).is_some_and(|folder| is_moved(id, folder));
            is_deleted(id) && around(node).any(is_in_moved)
        });
        folders.chain(inside.map(|(id, _)| id)).collect()
    }

    /// Asks the server what changed.
    pub fn pull(
        &mut self,
        server: &mut Server,
        kept: &mut BTreeSet<Vec<u8>>,
        fault: Option<Fault>,
    ) -> Result<(), String> {
        self.send(Vec::new(), server, kept, fault)
    }

    fn send(
        &mut self,
        batch: Vec<(Op, Option<Vec<u8>>)>,
        server: &mut Server,
        kept: &mut BTreeSet<Vec<u8>>,
        fault: Option<Fault>,
    ) -> Result<(), String> {
        let deleted = batch
            .iter()
            .filter(|(op, _)| matches!(op, Op::Delete { .. }));
        self.unanswered.extend(deleted.map(|(op, _)| op.id()));
        let answer = self.ask(self.cursor(), batch, server, kept, fault)?;
        answer.map_or(Ok(()), |answer| self.receive(&answer))
    }

    fn ask(
        &mut self,
        seen: Cursor,
        batch: Vec<(Op, Option<Vec<u8>>)>,
        server: &mut Server,
        kept: &mut BTreeSet<Vec<u8>>,
        fault: Option<Fault>,
    ) -> Result<Option<Answer>, String> {
        self.sent += 1;
        let request = Request {
            device: self.id,
            number: self.sent,
            seen,
            batch,
        };
        server.send(request, kept, fault)
    }

    fn cursor(&self) -> Cursor {
        self.cursors.last().copied().unwrap_or(Cursor::START)
    }

    /// The server was restored from an old backup, so this does the same as `compare` of the real
    /// device. Nothing is recorded before all of it is known. If the device is killed before that, it
    /// notices it again. False if there was no answer.
    fn start_over(
        &mut self,
        disk: &mut Disk,
        server: &mut Server,
        kept: &mut BTreeSet<Vec<u8>>,
        fault: Option<Fault>,
    ) -> Result<bool, String> {
        let answer = self.ask(Cursor::START, Vec::new(), server, kept, fault)?;
        let Some(mut journal) = answer.and_then(|answer| answer.entries) else {
            return Ok(false);
        };
        self.is_restored = false;
        trace::log(|| format!("    {} starts over", self.id));
        let mut common = Tree::default();
        let mut cursor = Cursor::START;
        let mut len = 0;
        for (entry, seen) in journal.iter().zip(&self.cursors) {
            let next = cursor.after(entry);
            if next != *seen {
                break;
            }
            let applied = common.apply(&entry.1);
            applied.map_err(|error| format!("engine refused {entry:?}: {error:?}"))?;
            (cursor, len) = (next, len + 1);
        }
        let later = Answer {
            device: self.id,
            seen: cursor,
            entries: Some(journal.split_off(len)),
        };
        if cursor == self.cursor() {
            return self.receive(&later).map(|()| true);
        }

        self.scan(disk)?;
        let (synced, local, ignored) = (&self.synced, &self.local, &self.ignored);
        let is_another = |id| (self.engine.is_another)(synced, id, &self.remote, local, ignored);
        let ids = disk.iter().map(|(_, entry)| entry.id);
        let ids = ids.filter(|&id| common.get(id).is_some() && is_another(id));
        for id in ids.collect::<Vec<_>>() {
            self.give_new_id(id, disk);
        }
        self.scan(disk)?;
        let items = disk.items();
        let here = self.local.iter();
        let here = here.filter(|(id, _)| !self.ignored.contains(id));
        let here = here.filter_map(|(id, _)| Some((id, items.get(&id)?.bytes.clone()?)));
        self.had = here.collect();
        let entries = journal.iter().chain(later.entries.iter().flatten());
        let outdated = self.outdated(entries, len);
        self.had.retain(|(id, bytes)| {
            let content = server::hash(bytes);
            let node = self.synced.get(*id);
            let is_synced = node.is_some_and(|node| node.kind == Kind::File(content));
            !is_synced || !outdated.contains(&(*id, content.0))
        });

        let ops: Vec<_> = journal.into_iter().map(|(_, op)| op).collect();
        let (synced, local, ignored) = (&mut self.synced, &self.local, &self.ignored);
        trace::log(|| format!("    common {}", server::show(&common)));
        (self.engine.rewind)(synced, &self.remote, local, ignored, &common, &ops);
        trace::log(|| format!("    after rewind {}", self.show()));
        self.remote = common;
        self.cursors.truncate(len);
        if engine::makes(60) {
            // The server may have done it before the restore.
            self.others.extend(mem::take(&mut self.unanswered));
        }
        // The device does not wait any more for what it sent before that. If the server still gets some of
        // it, that is like a change by another device.
        self.receive_from(&later, false)?;
        self.scan(disk).map(|()| true)
    }

    /// The versions in the journal of a restored server that this device knew, and that somebody has replaced
    /// or deleted there since. So whoever did that knew them too, and this device only has to follow. It
    /// knew the first `seen` entries, and its own ones after them. If it had seen a version come back after
    /// those, that is what the server has forgotten. The engine has no say in this, because it can be wrong.
    fn outdated<'a>(
        &self,
        entries: impl Iterator<Item = &'a (i64, Op)>,
        seen: usize,
    ) -> BTreeSet<(FileId, [u8; 32])> {
        let mut known = BTreeMap::new();
        let mut outdated = BTreeSet::new();
        for (index, (device, op)) in entries.enumerate() {
            let id = op.id();
            if matches!(op, Op::Edit { .. } | Op::Delete { .. })
                && let Some(content) = known.remove(&id)
            {
                let last = self.remote.get(id).map(|node| node.kind);
                if index >= seen || last != Some(Kind::File(content)) {
                    outdated.insert((id, content.0));
                }
            }
            if let Some(content) = op.content() {
                outdated.remove(&(id, content.0));
                if index < seen || *device == self.id as i64 {
                    known.insert(id, content);
                }
            }
        }
        outdated
    }

    pub fn receive(&mut self, answer: &Answer) -> Result<(), String> {
        self.receive_from(answer, true)
    }

    fn receive_from(&mut self, answer: &Answer, has_own: bool) -> Result<(), String> {
        let has_own = has_own || crate::old(9);
        if answer.seen != self.cursor() {
            // A later answer was faster.
            return Ok(());
        }
        let Some(entries) = &answer.entries else {
            self.is_restored = true;
            return Ok(());
        };
        let mut unanswered = mem::take(&mut self.unanswered);
        if engine::makes(60) {
            // What the server has not done, nobody else has heard of.
            let own = entries.iter().filter(|(device, _)| *device == self.id as i64);
            let done: BTreeSet<_> = own
                .filter(|(_, op)| matches!(op, Op::Delete { .. }))
                .map(|(_, op)| op.id())
                .collect();
            unanswered.retain(|id| done.contains(id));
        }
        if self.engine.gives_new_ids {
            self.others.extend(unanswered);
        }
        let mut created = Vec::new();
        for entry in entries {
            trace::log(|| format!("    {} receives {entry:?}", self.id));
            let (device, op) = entry;
            self.remote
                .apply(op)
                .map_err(|error| format!("engine refused {op:?} from the server: {error:?}"))?;
            self.cursors.push(self.cursor().after(entry));
            let is_own = has_own && *device == self.id as i64;
            if !is_own && matches!(op, Op::Create { .. }) {
                created.push(op.id());
            }
            if is_own {
                // Not known yet if the answer to the upload got lost. The disk has or had it, so
                // from here on only what the user does later counts as a change.
                self.synced.apply(op);
                match op {
                    Op::Create {
                        id, parent, name, ..
                    } => {
                        self.shared.insert(*id, Some((*parent, name.clone())));
                    }
                    Op::Move { id, parent, name } => self.move_shared(*id, *parent, name),
                    Op::Delete { id } => {
                        self.shared.remove(id);
                        self.is_outdated |= self.local.get(*id).is_some();
                    }
                    Op::Edit { .. } => {}
                }
            }
            if is_own && self.uploads.front() == Some(op) {
                self.uploads.pop_front();
            } else {
                self.forget_plans();
            }
        }
        let (synced, local, ignored) = (&self.synced, &self.local, &self.ignored);
        created.retain(|&id| (self.engine.is_another)(synced, id, &self.remote, local, ignored));
        self.others.extend(created);
        Ok(())
    }

    /// On a detour it has no place that both have. What takes the old one is something new.
    fn move_shared(&mut self, id: FileId, parent: FileId, name: &str) {
        if let Some(place) = self.shared.get_mut(&id) {
            *place = (!name.starts_with(DETOUR)).then(|| (parent, name.into()));
        }
    }

    fn forget_plans(&mut self) {
        self.asides.clear();
        self.held = Held::default();
        self.downloads.clear();
        self.uploads.clear();
    }

    /// Does the next step, on either side. False if there is none, or if what is left is not
    /// possible now.
    #[cfg(test)]
    pub fn sync_one(
        &mut self,
        disk: &mut Disk,
        server: &mut Server,
        kept: &mut BTreeSet<Vec<u8>>,
        rng: &mut Rand64,
        fault: Option<Fault>,
    ) -> Result<bool, String> {
        Ok(
            !self.start(disk, server, kept, fault)?
                || self.go_on(disk, server, kept, rng, fault)?,
        )
    }

    /// The first half of a step, which only plans. False if a restored server needs something else before.
    pub fn start(
        &mut self,
        disk: &mut Disk,
        server: &mut Server,
        kept: &mut BTreeSet<Vec<u8>>,
        fault: Option<Fault>,
    ) -> Result<bool, String> {
        if self.is_restored && !self.start_over(disk, server, kept, fault)? {
            return Ok(false);
        }
        self.prepare(disk)?;
        Ok(true)
    }

    pub fn go_on(
        &mut self,
        disk: &mut Disk,
        server: &mut Server,
        kept: &mut BTreeSet<Vec<u8>>,
        rng: &mut Rand64,
        fault: Option<Fault>,
    ) -> Result<bool, String> {
        let is_full = self.is_full || fault == Some(Fault::DiskFull);
        let names_fail = fault == Some(Fault::NamesFail);
        let is_possible = |op: &Op| match op {
            Op::Create { .. } => !is_full && !names_fail,
            Op::Edit { .. } => !is_full,
            Op::Move { .. } => !names_fail,
            Op::Delete { .. } => true,
        };
        while let Some(aside) = self.asides.pop_front() {
            // If an ignored folder gets another id, nothing on the disk changes.
            if aside.gives_new_id() || is_possible(&aside.op) {
                self.set_aside(&aside, disk)?;
                return Ok(true);
            }
            self.held.insert(&aside);
            if self.asides.is_empty() {
                self.plan(disk)?;
            }
        }
        // Neither side waits for the other, except for rules.
        let is_download = self.uploads.is_empty() || rng.rand_range(0..2) == 0;
        for is_download in [is_download, !is_download] {
            while is_download && let Some(op) = self.downloads.pop_front() {
                // Something further back may make room.
                if !self.held.allows_local(&op) || !is_possible(&op) {
                    self.left_out = true;
                } else if self.download(&op, disk, server, kept, fault)? {
                    return Ok(true);
                }
            }
            while !is_download && !self.uploads.is_empty() {
                if self.upload(disk, server, kept, fault)? {
                    return Ok(true);
                }
            }
        }
        // If a download ended a wait, a new plan has more to send: also what relied on that.
        Ok(self.waiting.iter().any(|op| !self.waits_for_rules(op)))
    }

    /// What has to make room, and the path that it should get.
    pub fn planned_names(&self) -> Vec<(String, String)> {
        let asides = self.asides.iter();
        let renames = asides.filter_map(|aside| match &aside.op {
            Op::Move { id, name, .. } => {
                let old = path(&self.local, *id);
                let new = match old.rsplit_once('/') {
                    Some((above, _)) => format!("{above}/{name}"),
                    None => name.clone(),
                };
                Some((old, new))
            }
            _ => None,
        });
        renames.collect()
    }

    /// Whether no rule applies to `id` in this place. On a detour it still has the place from before.
    fn is_exempt(&self, id: FileId, place: Option<&Place>) -> bool {
        let places = self.exempt.get(&id);
        let is_in = |it: &Vec<Place>| {
            place.is_some_and(|place| place.1.starts_with(DETOUR) || it.contains(place))
        };
        self.shared.contains_key(&id) || places.is_some_and(is_in)
    }

    /// Copies or renames something on the disk only, as if the user had done it.
    fn set_aside(&mut self, aside: &Aside, disk: &mut Disk) -> Result<(), String> {
        let is_current = self.is_current(aside.id, disk);
        trace::log(|| format!("    {} sets aside {aside:?}, {is_current}", self.id));
        let old_path = path(&self.local, aside.id);
        if aside.gives_new_id() {
            let id = aside.op.id();
            if is_current {
                disk.put(old_path, Entry { id, bytes: None });
                if let Some(real) = &mut self.real {
                    real.change_id(aside.id, id);
                }
                self.synced.change_id(aside.id, id);
                self.synced.apply(&aside.op);
                if let Some(node) = self.local.get(aside.id) {
                    self.shared.insert(id, Some(place(node)));
                }
                self.new_ids.push((aside.id, id));
                let exempt = self.exempt.values_mut().flatten();
                let before = self.stays_before.iter_mut().map(|(_, stay)| stay);
                let stays = self.stays.values_mut().chain(before);
                let places = stays.map(|stay| &mut stay.place).chain(exempt);
                let places = places.chain(&mut self.making_room);
                for (parent, _) in places.chain(self.shared.values_mut().flatten()) {
                    if *parent == aside.id {
                        *parent = id;
                    }
                }
            }
            return self.scan(disk);
        }
        let had_place = self.local.get(aside.id).map(place);
        let had_rules = self.local.get(aside.id).is_some_and(has_rules);
        self.local
            .apply(&aside.op)
            .map_err(|error| format!("engine refused {aside:?}: {error:?}"))?;
        let id = aside.op.id();
        let new_path = path(&self.local, id);
        let bytes = disk.get(&old_path).and_then(|entry| entry.bytes.clone());
        if !is_current || disk.get(&new_path).is_some() {
            // The user was faster.
            if is_current || id == aside.id && !self.ignored.contains(&id) {
                self.do_for_real(&aside.op, bytes.as_deref(), false, disk)?;
            } else if let Some(real) = &mut self.real
                && id != aside.id
            {
                // There is nothing to copy any more.
                real.read(aside.id, None)?;
            }
            return self.scan(disk);
        }
        if let Some(node) = self.local.get(id) {
            let place = place(node);
            if self.ignored.contains(&id) {
                let stay = Stay {
                    place,
                    rules: None,
                    has_made_room: true,
                    must_stay: true,
                };
                // The engine does not know yet that this is done, so it may take what is new in the old place
                // for the same file, saved anew.
                let before = self.stays.insert(id, stay);
                let before = before.filter(|_| crate::allows(9));
                let before = before.map(|stay| Stay {
                    must_stay: false,
                    ..stay
                });
                self.stays_before.extend(before.map(|stay| (id, stay)));
            } else if id != aside.id || self.is_exempt(id, had_place.as_ref()) {
                self.exempt.entry(id).or_default().push(place);
            }
        }
        if id == aside.id {
            self.synced.made_room(&aside.op);
            // What the last scan says about the rules would count as said without this file.
            self.is_outdated |= had_rules || self.local.get(id).is_some_and(has_rules);
            // If it only gets its old name back, the rules may decide again.
            if !old_path.contains(DETOUR) {
                self.note_stays_within(aside, true);
            }
            self.note_rules(disk, true);
            let before = (!self.stays.is_empty()).then(|| disk.clone());
            disk.relocate(&old_path, &new_path);
            self.moved.insert(id);
            if let Some(before) = before {
                self.note_lost_rules(&before, disk)?;
            }
            self.scanned.relocate(&old_path, &new_path);
        } else {
            self.find_private()?;
            let private = self.private.as_ref();
            if private.is_some_and(|private| private.contains(&aside.id)) {
                return Err(format!("copies {old_path:?}, which is ignored"));
            }
            disk.put(
                new_path,
                Entry {
                    id,
                    bytes: bytes.clone(),
                },
            );
        }
        self.do_for_real(&aside.op, bytes.as_deref(), true, disk)
    }

    /// The real folder has to do the same, or nothing if its user was faster.
    fn do_for_real(
        &mut self,
        op: &Op,
        bytes: Option<&[u8]>,
        is_possible: bool,
        disk: &Disk,
    ) -> Result<(), String> {
        let bytes = bytes.filter(|_| op.content().is_some());
        let real = self.real.as_mut();
        real.map_or(Ok(()), |real| {
            real.apply(op, bytes, is_possible, disk, &self.local)
        })
    }

    fn waits_for_rules(&self, op: &Op) -> bool {
        let waits_for_rules = self.engine.waits_for_rules;
        waits_for_rules(&self.synced, op, &self.remote, &self.local, &self.held)
    }

    /// Sends the next operation, or all that belong together at once. False if that is left out, because
    /// something is held or waits for rules, or because it relies on that.
    fn upload(
        &mut self,
        disk: &Disk,
        server: &mut Server,
        kept: &mut BTreeSet<Vec<u8>>,
        fault: Option<Fault>,
    ) -> Result<bool, String> {
        self.find_private()?;
        let len = engine::batch_len(&self.remote, &self.uploads);
        let mut ops = self.uploads.iter().take(len);
        let waiting = ops.clone().filter(|op| self.waits_for_rules(op));
        let waiting: Vec<_> = waiting.cloned().collect();
        let is_allowed = waiting.is_empty() && ops.clone().all(|op| self.held.allows_remote(op));
        let mut after = self.not_sent.then(|| self.remote.clone());
        if !is_allowed || !ops.all(|op| after.as_mut().is_none_or(|it| it.apply(op).is_ok())) {
            self.uploads.drain(..len);
            self.waiting.extend(waiting);
            self.not_sent = true;
            return Ok(false);
        }
        let has_moved = |op: &Op| {
            let above = |id: &FileId| Some(self.local.get(*id)?.parent);
            let node = self.local.get(op.id());
            let mut folders = iter::successors(node.map(|node| node.parent), above);
            matches!(op, Op::Create { .. }) && folders.any(|id| self.moved.contains(&id))
        };
        if self.uploads.iter().take(len).any(has_moved) {
            // The rules may forbid it by now.
            return self.scan(disk).map(|()| true);
        }
        let mut batch = Vec::new();
        for op in self.uploads.iter().take(len) {
            let content = op.content();
            let mut bytes = None;
            if content.is_some() {
                let id = op.id();
                let entry = disk.get(&path(&self.local, id));
                bytes = entry.and_then(|entry| entry.bytes.as_deref());
                let is_current = self.real.is_some() && self.is_current(id, disk);
                if let Some(real) = &mut self.real {
                    real.read(id, bytes.filter(|_| is_current))?;
                }
                if bytes.map(server::hash) != content {
                    // Changed, moved or gone since the scan.
                    return self.scan(disk).map(|()| true);
                }
            }
            if let Op::Create { id, .. } | Op::Edit { id, .. } = op
                && self
                    .private
                    .as_ref()
                    .is_some_and(|private| private.contains(id))
            {
                return Err(format!("sends {op:?}, which is ignored"));
            }
            if let Op::Delete { id } = op
                && let Some(node) = self.local.get(*id)
            {
                return Err(format!("{op:?}, but the user still has {:?}", node.name));
            }
            batch.push((op.clone(), bytes.map(<[u8]>::to_vec)));
        }
        trace::log(|| format!("    {} sends {batch:?}", self.id));
        self.send(batch, server, kept, fault).map(|()| true)
    }

    /// False, without any effect, if `op` relies on something that was left out.
    fn download(
        &mut self,
        op: &Op,
        disk: &mut Disk,
        server: &Server,
        kept: &BTreeSet<Vec<u8>>,
        fault: Option<Fault>,
    ) -> Result<bool, String> {
        let id = op.id();
        if let Op::Delete { .. } = op
            && let Some(node) = self.remote.get(id)
        {
            return Err(format!("{op:?}, but the server still has {:?}", node.name));
        }
        let bytes = match op.content().map(|content| server.read(content)) {
            Some(None) if server.was_restored() => {
                // The plan is older than that. The device notices it with its next request.
                self.left_out = true;
                return Ok(false);
            }
            Some(bytes) => Some(bytes.ok_or("server lost a file")?.to_vec()),
            None => None,
        };
        let old_path = path(&self.local, id);
        let node = self.local.get(id);
        let had_rules = node.is_some_and(has_rules);
        let is_folder = node.is_some_and(|node| node.kind == Kind::Folder);
        let is_kept = !matches!(op, Op::Edit { .. }) || self.is_kept(id, disk);
        let mut is_current = match op {
            Op::Create { .. } => true,
            Op::Edit { .. } => self.is_current(id, disk) && is_kept,
            Op::Move { .. } | Op::Delete { .. } => self.is_current(id, disk),
        };
        match self.local.apply(op) {
            Ok(()) => {}
            Err(_) if self.left_out => return Ok(false),
            Err(error) => return Err(format!("engine refused {op:?}: {error:?}")),
        }
        let new_path = path(&self.local, id);
        is_current &= match op {
            Op::Create { parent, .. } | Op::Move { parent, .. } => {
                self.is_current(*parent, disk) && disk.get(&new_path).is_none()
            }
            Op::Edit { .. } => true,
            Op::Delete { .. } => disk.is_empty_folder(&old_path),
        };
        trace::log(|| format!("    {} downloads {op:?}, {is_current}", self.id));
        if !is_current {
            // The user was faster. Whatever is there now must not be touched.
            if is_kept && !self.ignored.contains(&id) {
                self.do_for_real(op, bytes.as_deref(), false, disk)?;
            }
            return self.scan(disk).map(|()| true);
        }
        self.note_rules(disk, true);
        // A large disk takes too long to copy before every step.
        let before = (!self.stays.is_empty()).then(|| disk.clone());
        let real_bytes = bytes.clone();
        let replaced = match op {
            Op::Create { parent, name, .. } => {
                self.shared.insert(id, Some((*parent, name.clone())));
                disk.put(new_path, Entry { id, bytes })
            }
            Op::Edit { .. } => disk.put(new_path, Entry { id, bytes }),
            Op::Move { parent, name, .. } => {
                if fault == Some(Fault::Killed) {
                    let place = self.shared.get(&id).cloned().flatten();
                    self.moved_from = place.map(|place| (id, place));
                }
                self.move_shared(id, *parent, name);
                disk.relocate(&old_path, &new_path);
                self.moved.insert(id);
                None
            }
            Op::Delete { .. } => {
                // What takes its place from now on is something new.
                self.shared.remove(&id);
                disk.remove(&old_path)
            }
        };
        self.do_for_real(op, real_bytes.as_deref(), true, disk)?;
        if fault != Some(Fault::Killed) {
            self.synced.apply(op);
        } else if let Op::Create { .. } = op {
            self.not_recorded = Some(id);
        }
        if let Some(before) = before {
            self.note_lost_rules(&before, disk)?;
        }
        if had_rules || self.local.get(id).is_some_and(has_rules) {
            self.scan(disk)?;
        } else if let Op::Move { .. } = op {
            // The rules may say something else about what is ignored in it.
            self.is_outdated |= is_folder && !self.ignored.is_empty();
        }
        match replaced.and_then(|entry| entry.bytes) {
            Some(bytes) if !kept.contains(&bytes) && !disk.has(&bytes) => {
                Err(format!("lost {bytes:?}, which was never sent, to {op:?}"))
            }
            _ => Ok(true),
        }
    }

    /// Whether the content of `id` is on the server or in another file on the disk. A conflict copy
    /// was there when the plan was made, but the user may have changed it since.
    fn is_kept(&self, id: FileId, disk: &Disk) -> bool {
        let kind = |node: Option<&Node>| node.map(|node| node.kind);
        let content = kind(self.local.get(id));
        let has_content = |node| kind(Some(node)) == content;
        kind(self.synced.get(id)) == content
            || self.remote.iter().any(|(_, node)| has_content(node))
            || self.local.iter().any(|(other, node)| {
                other != id && has_content(node) && self.is_current(other, disk)
            })
    }

    /// Whether the disk still has `id` where and as it was at the last scan. It has not if one of the
    /// folders on the way there is another one now, even with the same name.
    fn is_current(&self, id: FileId, disk: &Disk) -> bool {
        let entry = disk.get(&path(&self.local, id));
        id == FileId::ROOT
            || entry.zip(self.local.get(id)).is_some_and(|(entry, node)| {
                let kind = server::kind(entry.bytes.as_deref());
                entry.id == id && node.kind == kind && self.is_current(node.parent, disk)
            })
    }
}

fn place(node: &Node) -> Place {
    (node.parent, node.name.clone())
}

/// Whether `node` says what is ignored.
fn has_rules(node: &Node) -> bool {
    node.kind != Kind::Folder && RULE_FILES.contains(&&*node.name)
}

/// What decides in the folder at `path` about everything in it.
fn ignore_files<'a>(path: &str, disk: &'a Disk) -> Result<IgnoreFiles<'a>, String> {
    let within = match path {
        "" => String::new(),
        _ => format!("{path}/"),
    };
    let read = |name: &str| {
        let entry = disk.get(&format!("{within}{name}"));
        entry.and_then(|entry| entry.bytes.as_deref())
    };
    let [gitignore, cloudignore, laguneignore] =
        RULE_FILES.map(|name| read(name).unwrap_or_default());
    let mut repository = None;
    if disk.get(&format!("{within}.git")).is_some() {
        let tracked = read(".git/index").map_or(Some(Tracked::default()), Tracked::parse);
        repository = Some(tracked.ok_or_else(|| format!("damaged index in {path:?}"))?);
    }
    Ok(IgnoreFiles {
        gitignore,
        cloudignore,
        laguneignore,
        repository,
    })
}
