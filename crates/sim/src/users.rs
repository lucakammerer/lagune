use std::{collections::BTreeSet, iter};

use engine::FileId;

use crate::disk::{Item, Items};

/// A part of the synced folder that a change writes or relies on. Moving a file and editing it
/// touch different parts, so two users can do both at once.
#[derive(PartialEq, Eq)]
enum Part {
    Existence(FileId),
    Place(FileId),
    Content(FileId),
    /// A name in a folder, taken or free.
    Name(FileId, String),
}

struct Touch {
    device: usize,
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
    /// They did since the last pause, so `wanted` is only one of many good outcomes.
    pub contradicted: bool,
    /// The bytes that no user replaced or deleted after seeing them. Bytes that were written
    /// twice are left out, because it is not known which of the two a user meant.
    pub latest: BTreeSet<Vec<u8>>,
    written: BTreeSet<Vec<u8>>,
    log: Vec<Touch>,
    /// How long the log was when a device had last sent everything.
    sent: Vec<usize>,
    /// For every device: up to where in the log it has what each of the others did.
    arrived: Vec<Vec<usize>>,
}

impl Users {
    pub fn new(devices: usize) -> Self {
        Self {
            wanted: Items::new(),
            may_contradict: false,
            contradicted: false,
            latest: BTreeSet::new(),
            written: BTreeSet::new(),
            log: Vec::new(),
            sent: vec![0; devices],
            arrived: vec![vec![0; devices]; devices],
        }
    }

    /// `device` has sent everything and has everything the server knows.
    pub fn synced(&mut self, device: usize) {
        self.sent[device] = self.log.len();
        self.arrived[device] = self.sent.clone();
    }

    /// The user of `device` wants to change `old` to `new`. False if that would contradict a
    /// change that has not arrived there yet, unless they may. Otherwise it is wanted everywhere
    /// from now on.
    pub fn change(&mut self, device: usize, old: &Items, new: &Items) -> bool {
        let touches = touches(device, old, new);
        let contradicts = |(index, earlier): (usize, &Touch)| {
            index >= self.arrived[device][earlier.device]
                && earlier.device != device
                && touches
                    .iter()
                    .any(|touch| touch.part == earlier.part && (touch.is_write || earlier.is_write))
        };
        if self.log.iter().enumerate().any(contradicts) {
            if !self.may_contradict {
                return false;
            }
            self.contradicted = true;
        }
        self.log.extend(touches);
        self.record(old, new);
        self.wanted
            .retain(|id, _| !old.contains_key(id) || new.contains_key(id));
        for (id, new) in new {
            let Some(old) = old.get(id) else {
                self.wanted.insert(*id, new.clone());
                continue;
            };
            // Only what changed here. The rest may have changed elsewhere, or be gone.
            let Some(wanted) = self.wanted.get_mut(id) else {
                continue;
            };
            if old.place != new.place {
                wanted.place = new.place.clone();
            }
            if old.bytes != new.bytes {
                wanted.bytes = new.bytes.clone();
            }
        }
        true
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

fn touches(device: usize, old: &Items, new: &Items) -> Vec<Touch> {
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
    for (&id, item) in old.iter().filter(|(id, _)| !new.contains_key(id)) {
        writes.extend([Part::Existence(id), Part::Place(id), Part::Content(id)]);
        writes.push(name(item));
    }
    let touch = |is_write| {
        move |part| Touch {
            device,
            part,
            is_write,
        }
    };
    let writes = writes.into_iter().map(touch(true));
    writes.chain(reads.into_iter().map(touch(false))).collect()
}
