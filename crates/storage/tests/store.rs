use std::{
    collections::HashSet,
    fs,
    io::ErrorKind,
    path::{Path, PathBuf},
    thread,
};

use storage::Store;

fn empty_folder(test: &str) -> PathBuf {
    let folder = Path::new(env!("CARGO_TARGET_TMPDIR")).join(test);
    if folder.exists() {
        fs::remove_dir_all(&folder).unwrap();
    }
    fs::create_dir(&folder).unwrap();
    folder
}

/// Every file that is not empty, so not the lock.
fn files(folder: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    for entry in fs::read_dir(folder).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            files.extend(self::files(&path));
        } else if fs::metadata(&path).unwrap().len() > 0 {
            files.push(path);
        }
    }
    files
}

#[test]
fn a_chunk_is_there_after_a_restart_and_only_once() {
    let folder = empty_folder("restart");
    let store = Store::open(&folder).unwrap();
    let hash = store.put(b"some bytes").unwrap();
    assert_eq!(hash, blake3::hash(b"some bytes"));
    assert_eq!(store.put(b"some bytes").unwrap(), hash);
    let empty = store.put(b"").unwrap();
    drop(store);

    let store = Store::open(&folder).unwrap();
    assert_eq!(store.get(&hash).unwrap(), b"some bytes");
    assert_eq!(store.get(&empty).unwrap(), b"");
    assert_eq!(files(&folder).len(), 1);
    let missing = store.get(&blake3::hash(b"other bytes")).unwrap_err();
    assert_eq!(missing.kind(), ErrorKind::NotFound);
}

#[test]
fn damage_is_detected_and_repaired_by_the_same_bytes() {
    let folder = empty_folder("damage");
    let store = Store::open(&folder).unwrap();
    let good = b"some bytes";
    let hash = store.put(good).unwrap();
    let [file] = &files(&folder)[..] else {
        panic!("not one file");
    };

    let flipped = (0..good.len() * 8).map(|bit| {
        let mut bytes = good.to_vec();
        bytes[bit / 8] ^= 1 << (bit % 8);
        bytes
    });
    let cut_off = (0..good.len()).map(|len| good[..len].to_vec());
    let too_long = [[good, &b"\0"[..]].concat()];
    for bad in flipped.chain(cut_off).chain(too_long) {
        fs::write(file, &bad).unwrap();
        let error = store.get(&hash).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::InvalidData, "{bad:?}");

        // A device that still has the bytes sends them again. That it is there already must not
        // be a reason to throw them away.
        assert_eq!(store.put(good).unwrap(), hash);
        assert_eq!(store.get(&hash).unwrap(), good);
    }
}

/// A bad place on the disk is damage too. If the device only got an error, it would never send the
/// chunk again, and no file with this chunk could be synced any more.
#[cfg(target_os = "linux")]
#[test]
fn a_chunk_that_the_disk_cannot_read_is_damaged() {
    let folder = empty_folder("unreadable");
    let store = Store::open(&folder).unwrap();
    let hash = store.put(b"some bytes").unwrap();
    let [file] = &files(&folder)[..] else {
        panic!("not one file");
    };
    fs::remove_file(file).unwrap();
    // There is nothing at address 0, so reading this fails with the same error as a broken disk.
    std::os::unix::fs::symlink("/proc/self/mem", file).unwrap();
    assert_eq!(fs::read(file).unwrap_err().raw_os_error(), Some(5));
    assert_eq!(store.get(&hash).unwrap_err().kind(), ErrorKind::InvalidData);

    store.put(b"some bytes").unwrap();
    assert_eq!(store.get(&hash).unwrap(), b"some bytes");
}

/// Whoever reads meanwhile gets the damaged chunk or the new one, but never none.
#[test]
fn a_chunk_is_never_away_while_it_is_repaired() {
    let folder = empty_folder("repair");
    let store = Store::open(&folder).unwrap();
    let good = vec![7; 100_000];
    let hash = store.put(&good).unwrap();
    let [file] = &files(&folder)[..] else {
        panic!("not one file");
    };
    let bad = folder.join("bad");
    for _ in 0..50 {
        fs::write(&bad, b"bad").unwrap();
        fs::rename(&bad, file).unwrap();
        thread::scope(|scope| {
            let repairs = [(); 2].map(|()| scope.spawn(|| store.put(&good).unwrap()));
            while !repairs.iter().all(|repair| repair.is_finished()) {
                match store.get(&hash) {
                    Ok(bytes) => assert!(bytes == good),
                    Err(error) => assert_eq!(error.kind(), ErrorKind::InvalidData),
                }
            }
        });
        assert!(store.get(&hash).unwrap() == good);
    }
}

#[test]
fn what_could_not_be_finished_leaves_nothing_behind() {
    let folder = empty_folder("unfinished");
    let store = Store::open(&folder).unwrap();
    let hash = store.put(b"some bytes").unwrap();
    let [file] = &files(&folder)[..] else {
        panic!("not one file");
    };
    fs::remove_file(file).unwrap();
    // Something that cannot be replaced by a file.
    fs::create_dir(file).unwrap();
    store.put(b"some bytes").unwrap_err();
    // This does not say that the chunk is damaged, so no device may have to send it again.
    let error = store.get(&hash).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::IsADirectory);
    assert_eq!(files(&folder), [] as [PathBuf; 0]);
    drop(store);

    // As if the process had been killed while it wrote.
    fs::write(folder.join("unfinished/0"), b"some").unwrap();
    Store::open(&folder).unwrap();
    assert_eq!(files(&folder), [] as [PathBuf; 0]);
}

/// The collection of garbage removes what is listed and not needed, so nothing else may be in the list.
#[test]
fn only_chunks_are_listed_and_only_the_one_that_is_meant_is_removed() {
    let folder = empty_folder("list");
    let store = Store::open(&folder).unwrap();
    assert_eq!(store.list().unwrap(), HashSet::new());
    let [a, b] = [b"a", b"b"].map(|bytes| store.put(bytes).unwrap());
    let place = |within: &str, name: &str| folder.join(within).join(name);
    let name = a.to_string();
    let [start, other] = [&name[..2], &b.to_string()[..2]];
    let not_chunks = [
        place(".", &name),
        place("unfinished", &name),
        place(other, &name),
        place(start, &name.to_uppercase()),
        place(start, &name[..63]),
        place(start, "notes.txt"),
    ];
    for path in &not_chunks {
        fs::write(path, b"x").unwrap();
    }
    assert_eq!(store.list().unwrap(), HashSet::from([a, b]));

    store.remove(&a).unwrap();
    assert_eq!(store.get(&a).unwrap_err().kind(), ErrorKind::NotFound);
    assert_eq!(store.get(&b).unwrap(), b"b");
    assert_eq!(store.list().unwrap(), HashSet::from([b]));
    assert!(not_chunks.iter().all(|path| path.exists()));
}

/// The second process would throw away what the first one is writing.
#[test]
fn only_one_process_uses_a_store() {
    let folder = empty_folder("lock");
    let store = Store::open(&folder).unwrap();
    let error = Store::open(&folder).err().unwrap();
    assert_eq!(error.kind(), ErrorKind::WouldBlock);
    drop(store);
    Store::open(&folder).unwrap();
}

#[test]
fn threads_can_put_the_same_chunk_at_once() {
    let folder = empty_folder("threads");
    let store = Store::open(&folder).unwrap();
    for round in 0..20_u8 {
        let bytes = vec![round; 100_000];
        thread::scope(|scope| {
            for _ in 0..4 {
                scope.spawn(|| {
                    let hash = store.put(&bytes).unwrap();
                    assert!(store.get(&hash).unwrap() == bytes);
                });
            }
        });
    }
    assert_eq!(files(&folder).len(), 20);
}
