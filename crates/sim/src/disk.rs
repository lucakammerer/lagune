use std::collections::BTreeMap;

use oorandom::Rand64;

/// Few names, so that they collide often. The last two look the same but differ in Unicode form.
const NAMES: [&str; 6] = ["a", "A", "b", "c", "\u{e9}", "e\u{301}"];

pub struct Entry {
    /// Stays the same when the entry moves, and is never used again.
    pub inode: u64,
    /// `None` for a folder.
    pub bytes: Option<Vec<u8>>,
}

/// The synced folder of one device, by path. It knows nothing of the engine, so that both cannot
/// share a mistake.
#[derive(Default)]
pub struct Disk {
    entries: BTreeMap<String, Entry>,
    inodes: u64,
}

impl Disk {
    /// Every folder comes before its content.
    pub fn iter(&self) -> impl Iterator<Item = (&str, &Entry)> {
        self.entries.iter().map(|(path, entry)| (&**path, entry))
    }

    pub fn read(&self, path: &str) -> Option<&[u8]> {
        self.entries.get(path)?.bytes.as_deref()
    }

    /// The user does something. What an operating system would refuse has no effect.
    pub fn change(&mut self, rng: &mut Rand64) {
        match rng.rand_range(0..8) {
            0 | 1 => {
                let path = self.any_place(rng);
                self.create(path, None);
            }
            2 | 3 => {
                let path = self.any_place(rng);
                self.write(path, rng);
            }
            4 => {
                if let Some(path) = self.any_entry(rng) {
                    self.write(path, rng);
                }
            }
            5 => {
                if let Some(from) = self.any_entry(rng) {
                    let to = self.any_place(rng);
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
    fn any_place(&self, rng: &mut Rand64) -> String {
        let folders = self.iter().filter(|(_, entry)| entry.bytes.is_none());
        let mut parents = vec![String::new()];
        parents.extend(folders.map(|(path, _)| format!("{path}/")));
        let parent = pick(&parents, rng).map_or("", |parent| parent);
        let name = pick(&NAMES, rng).map_or("", |name| name);
        format!("{parent}{name}")
    }

    /// Creates a file or, without bytes, a folder. What exists already stays as it is.
    pub fn create(&mut self, path: String, bytes: Option<Vec<u8>>) {
        self.inodes += 1;
        let inode = self.inodes;
        self.entries.entry(path).or_insert(Entry { inode, bytes });
    }

    /// Creates or overwrites a file. The bytes sometimes equal those of another file or version.
    pub fn write(&mut self, path: String, rng: &mut Rand64) {
        let bytes = rng.rand_range(0..100).to_string().into_bytes();
        match self.entries.get_mut(&path) {
            Some(Entry {
                bytes: Some(old), ..
            }) => *old = bytes,
            Some(_) => {}
            None => self.create(path, Some(bytes)),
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

    fn swap(&mut self, one: &str, other: &str) {
        if !is_within(one, other) && !is_within(other, one) {
            self.relocate(one, "swap");
            self.relocate(other, one);
            self.relocate("swap", other);
        }
    }

    fn relocate(&mut self, from: &str, to: &str) {
        let moved: Vec<_> = self
            .entries
            .extract_if(.., |path, _| is_within(path, from))
            .collect();
        for (path, entry) in moved {
            self.entries.insert(path.replacen(from, to, 1), entry);
        }
    }
}

fn is_within(path: &str, folder: &str) -> bool {
    path.strip_prefix(folder)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

fn pick<'a, T>(items: &'a [T], rng: &mut Rand64) -> Option<&'a T> {
    let index = rng.rand_range(0..items.len().max(1) as u64);
    items.get(index as usize)
}
