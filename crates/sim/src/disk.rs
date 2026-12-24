use std::collections::BTreeMap;

use engine::{FileId, RULE_FILES};
use oorandom::Rand64;

use crate::DETOUR;

/// Few names, so that they collide often. The last two look the same but differ in Unicode form.
pub const NAMES: [&str; 6] = ["a", "A", "b", "c", "\u{e9}", "e\u{301}"];
/// The same for users who also have rules and repositories.
pub const NAMES_WITH_RULES: [&str; 9] = [
    "a",
    "A",
    "b",
    "c",
    "\u{e9}",
    "e\u{301}",
    RULE_FILES[0],
    RULE_FILES[1],
    ".git",
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    /// Stays the same when the entry moves, and is never used again. A real device has to find
    /// it by inode number.
    pub id: FileId,
    /// `None` for a folder.
    pub bytes: Option<Vec<u8>>,
}

/// A file or folder, seen without the ones above it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Item {
    /// The folder it is in, and its name there.
    pub place: (FileId, String),
    /// `None` for a folder.
    pub bytes: Option<Vec<u8>>,
}

pub type Items = BTreeMap<FileId, Item>;

/// The synced folder of one device, by path. It does not use the engine's tree, so that both
/// cannot share a mistake.
#[derive(Clone, Default)]
pub struct Disk {
    entries: BTreeMap<String, Entry>,
}

impl Disk {
    /// Every folder comes before its content.
    pub fn iter(&self) -> impl Iterator<Item = (&str, &Entry)> {
        self.entries.iter().map(|(path, entry)| (&**path, entry))
    }

    pub fn items(&self) -> Items {
        let entries = self.iter().map(|(path, entry)| {
            let (parent, name) = path.rsplit_once('/').unwrap_or(("", path));
            let parent = self.get(parent).map_or(FileId::ROOT, |parent| parent.id);
            let bytes = entry.bytes.clone();
            let place = (parent, name.to_string());
            (entry.id, Item { place, bytes })
        });
        entries.collect()
    }

    pub fn get(&self, path: &str) -> Option<&Entry> {
        self.entries.get(path)
    }

    pub fn has(&self, bytes: &[u8]) -> bool {
        let mut entries = self.entries.values();
        entries.any(|entry| entry.bytes.as_deref() == Some(bytes))
    }

    pub fn is_empty_folder(&self, path: &str) -> bool {
        let within = format!("{path}/");
        let mut from_first = self.entries.range(within.clone()..);
        from_first
            .next()
            .is_none_or(|(first, _)| !first.starts_with(&within))
    }

    /// What was there before is returned.
    pub fn put(&mut self, path: String, entry: Entry) -> Option<Entry> {
        self.entries.insert(path, entry)
    }

    pub fn remove(&mut self, path: &str) -> Option<Entry> {
        self.entries.remove(path)
    }

    /// The user does something. What an operating system would refuse has no effect.
    pub fn change(&mut self, names: &[&str], rng: &mut Rand64) {
        match rng.rand_range(0..8) {
            0 | 1 => {
                let path = self.any_place(names, rng);
                self.create(path, None, rng);
            }
            2 | 3 => {
                let path = self.any_place(names, rng);
                self.write(path, rng);
            }
            4 => {
                if let Some(path) = self.any_entry(rng) {
                    self.write(path, rng);
                }
            }
            5 => {
                if let Some(from) = self.any_entry(rng) {
                    let to = self.any_place(names, rng);
                    self.rename(&from, &to);
                }
            }
            6 => {
                if let (Some(one), Some(other)) = (self.any_entry(rng), self.any_entry(rng)) {
                    self.swap(&one, &other);
                }
            }
            _ => {
                if let Some(path) = self.any_entry(rng) {
                    self.entries.retain(|other, _| !is_within(other, &path));
                }
            }
        }
    }

    fn any_entry(&self, rng: &mut Rand64) -> Option<String> {
        let paths: Vec<_> = self.entries.keys().collect();
        pick(&paths, rng).map(|path| path.to_string())
    }

    /// A path in an existing folder, free or taken.
    fn any_place(&self, names: &[&str], rng: &mut Rand64) -> String {
        let folders = self.iter().filter(|(_, entry)| entry.bytes.is_none());
        let mut parents = vec![String::new()];
        parents.extend(folders.map(|(path, _)| format!("{path}/")));
        let parent = pick(&parents, rng).map_or("", |parent| parent);
        let name = pick(names, rng).map_or("", |name| name);
        format!("{parent}{name}")
    }

    /// Creates a file or, without bytes, a folder. What exists already stays as it is.
    pub fn create(&mut self, path: String, bytes: Option<Vec<u8>>, rng: &mut Rand64) {
        let id = FileId(u128::from(rng.rand_u64()) << 64 | u128::from(rng.rand_u64()));
        self.entries.entry(path).or_insert(Entry { id, bytes });
    }

    /// Creates or overwrites a file. The bytes sometimes equal those of another file or version.
    pub fn write(&mut self, path: String, rng: &mut Rand64) {
        let is_rules = RULE_FILES.contains(&path.rsplit('/').next().unwrap_or_default());
        let bytes = if is_rules {
            rules(rng)
        } else {
            rng.rand_range(0..100).to_string()
        };
        let bytes = bytes.into_bytes();
        match self.entries.get_mut(&path) {
            Some(Entry {
                bytes: Some(old), ..
            }) => *old = bytes,
            Some(_) => {}
            None => self.create(path, Some(bytes), rng),
        }
    }

    /// Like `rename(2)`: a file replaces another file, which is how many programs save.
    fn rename(&mut self, from: &str, to: &str) {
        let is_file = |path| self.entries.get(path).map(|entry| entry.bytes.is_some());
        let is_possible = match is_file(to) {
            Some(target_is_file) => target_is_file && is_file(from) == Some(true),
            None => true,
        };
        if is_possible && !is_within(to, from) {
            self.relocate(from, to);
        }
    }

    /// Not with something on a detour, because no user gives another file that name.
    pub fn swap(&mut self, one: &str, other: &str) {
        let is_on_detour = |path: &str| {
            let name = path.rsplit('/').next();
            name.is_some_and(|name| name.starts_with(DETOUR))
        };
        if [one, other].into_iter().any(is_on_detour) {
            return;
        }
        if !is_within(one, other) && !is_within(other, one) {
            self.relocate(one, "swap");
            self.relocate(other, one);
            self.relocate("swap", other);
        }
    }

    /// Whatever has the id `old` gets the id `new`. False if there is nothing.
    pub fn change_id(&mut self, old: FileId, new: FileId) -> bool {
        let entry = self.entries.values_mut().find(|entry| entry.id == old);
        entry.map(|entry| entry.id = new).is_some()
    }

    pub fn relocate(&mut self, from: &str, to: &str) {
        let moved: Vec<_> = self
            .entries
            .extract_if(.., |path, _| is_within(path, from))
            .collect();
        for (path, entry) in moved {
            self.entries.insert(path.replacen(from, to, 1), entry);
        }
    }
}

/// A few lines for a `.gitignore` or `.cloudignore`.
fn rules(rng: &mut Rand64) -> String {
    let lines = (0..rng.rand_range(1..4)).map(|_| {
        let mut maybe = |text| if rng.rand_range(0..4) == 0 { text } else { "" };
        let (negation, start, end) = (maybe("!"), maybe("/"), maybe("/"));
        let name = pick(&NAMES_WITH_RULES, rng).map_or("", |name| name);
        format!("{negation}{start}{name}{end}\n")
    });
    lines.collect()
}

fn is_within(path: &str, folder: &str) -> bool {
    path.strip_prefix(folder)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

fn pick<'a, T>(items: &'a [T], rng: &mut Rand64) -> Option<&'a T> {
    let index = rng.rand_range(0..items.len().max(1) as u64);
    items.get(index as usize)
}
