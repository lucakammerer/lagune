//! What a power failure leaves on the disk. A kill does not show that, because the system still has
//! everything that was written.

use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsString,
    fs,
    os::unix::ffi::OsStringExt,
    path::{Path, PathBuf},
};

/// By path in the folder of the server. A folder has no number.
type Names = BTreeMap<PathBuf, Option<usize>>;

/// The folder of the server as `strace -y -xx` saw it change.
#[derive(Default)]
pub struct Disk {
    files: Vec<Bytes>,
    names: Names,
    /// Those that are on the disk for sure.
    safe_names: Names,
    /// What the devices were told, which is not in the folder.
    told: Vec<u8>,
}

#[derive(Default)]
struct Bytes {
    len: usize,
    safe: Vec<u8>,
    /// Since the last sync.
    changes: Vec<Change>,
}

enum Change {
    /// At most one sector, because a disk writes no more than that at once.
    Write(usize, Vec<u8>),
    Resize(usize),
}

const SECTOR: usize = 512;

impl Bytes {
    fn write(&mut self, mut start: usize, mut bytes: &[u8]) {
        self.len = self.len.max(start + bytes.len());
        while !bytes.is_empty() {
            let (sector, rest) = bytes.split_at(bytes.len().min(SECTOR - start % SECTOR));
            self.changes.push(Change::Write(start, sector.into()));
            start += sector.len();
            bytes = rest;
        }
    }

    fn resize(&mut self, len: usize) {
        self.len = len;
        self.changes.push(Change::Resize(len));
    }

    /// What is safe, and those later changes that `arrives` says.
    fn after(&self, mut arrives: impl FnMut() -> bool) -> Vec<u8> {
        let mut bytes = self.safe.clone();
        for change in self.changes.iter().filter(|_| arrives()) {
            match change {
                Change::Write(start, new) => {
                    let end = start + new.len();
                    bytes.resize(bytes.len().max(end), 0);
                    bytes[*start..end].copy_from_slice(new);
                }
                Change::Resize(len) => bytes.resize(*len, 0),
            }
        }
        bytes
    }
}

impl Disk {
    /// Does what a line of the trace says. Returns whether it told a device something.
    pub fn follow(&mut self, folder: &Path, line: &str) -> bool {
        // Whoever was killed has not done the last one.
        let Some((call, (args, result))) = line
            .split_once('(')
            .and_then(|(call, rest)| Some((call, rest.rsplit_once(" = ")?)))
        else {
            return false;
        };
        let strings: Vec<_> = args.split(['"', '<', '>']).skip(1).step_by(2).collect();
        let strings: Vec<_> = strings.into_iter().map(unescape).collect();
        let path = |index: usize| PathBuf::from(OsString::from_vec(strings[index].clone()));
        let number = || {
            let args = args.trim_end().trim_end_matches(')');
            args.rsplit(", ").next().unwrap().parse().unwrap()
        };
        let place = match call {
            // The first one is the folder that the path starts in, if strace names it.
            "openat" | "unlinkat" if strings.len() == 2 => path(0).join(path(1)),
            _ => path(0),
        };
        if place == folder.with_extension("told") {
            if call == "openat" {
                self.told.clear();
            } else {
                self.told.extend(&strings[1]);
            }
            return call == "write";
        }
        let Ok(place) = place.strip_prefix(folder) else {
            return false;
        };
        let has_failed = result.starts_with('-');
        if result.starts_with('?') || has_failed && call != "fsync" {
            return false;
        }

        if call == "openat" && args.contains("O_CREAT") && !self.names.contains_key(place) {
            self.names.insert(place.into(), Some(self.files.len()));
            self.files.push(Bytes::default());
        }
        let file = self.names.get(place).copied().flatten();
        let file = file.map(|file| &mut self.files[file]);
        match (call, file) {
            ("openat", Some(file)) if args.contains("O_TRUNC") => file.resize(0),
            ("openat", _) => {}
            ("write", Some(file)) => file.write(file.len, &strings[1]),
            ("pwrite64", Some(file)) => file.write(number(), &strings[1]),
            ("ftruncate", Some(file)) => file.resize(number()),
            ("fsync", Some(file)) => {
                if !has_failed {
                    file.safe = file.after(|| true);
                }
                // Also after an error: Linux does not try again, and the next sync reports nothing.
                file.changes.clear();
            }
            ("fsync", None) if !has_failed => {
                let is_here = |path: &Path| path.parent() == Some(place);
                self.safe_names.retain(|path, _| !is_here(path));
                let names = self.names.iter().filter(|(path, _)| is_here(path));
                self.safe_names
                    .extend(names.map(|(path, &file)| (path.clone(), file)));
            }
            ("fsync", None) => {}
            ("mkdir", _) => {
                self.names.insert(place.into(), None);
            }
            ("unlink" | "unlinkat" | "rmdir", _) => {
                self.names.remove(place);
            }
            ("rename", _) => {
                let file = self.names.remove(place).unwrap();
                let place = path(1).strip_prefix(folder).unwrap().into();
                self.names.insert(place, file);
            }
            _ => panic!("what does this do? {line}"),
        }
        false
    }

    /// Makes `folder` what the disk has after a power failure now. Of what is not safe, that is what
    /// `arrives` says.
    pub fn after_power_failure(&self, folder: &Path, mut arrives: impl FnMut() -> bool) {
        let _ = fs::remove_dir_all(folder);
        fs::create_dir(folder).unwrap();
        fs::write(folder.with_extension("told"), &self.told).unwrap();
        let places: BTreeSet<_> = self.names.keys().chain(self.safe_names.keys()).collect();
        for place in places {
            let names = if arrives() {
                &self.names
            } else {
                &self.safe_names
            };
            let path = folder.join(place);
            if !path.parent().unwrap().is_dir() {
                continue;
            }
            match names.get(place) {
                Some(Some(file)) => {
                    fs::write(path, self.files[*file].after(&mut arrives)).unwrap();
                }
                Some(None) => fs::create_dir(path).unwrap(),
                None => {}
            }
        }
    }
}

/// With `-xx`, strace writes every byte of a string like this: `\x2f`.
fn unescape(string: &str) -> Vec<u8> {
    match string.strip_prefix("\\x") {
        Some(bytes) => bytes
            .split("\\x")
            .map(|byte| u8::from_str_radix(byte, 16).unwrap())
            .collect(),
        None => string.into(),
    }
}
