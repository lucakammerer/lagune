//! A device with many files, all of them empty.

use std::{fs, os::unix::fs::PermissionsExt, path::Path};

use engine::{Content, FileId, Kind, Op};
use protocol::Batch;

const FILES_PER_FOLDER: usize = 50;
const FOLDERS_PER_FOLDER: usize = 100;

/// The file with this number, in one of the folders in one of the topmost folders.
pub fn path(file: usize) -> String {
    let folder = file / FILES_PER_FOLDER;
    let topmost = folder / FOLDERS_PER_FOLDER;
    format!("library-{topmost}/module-{folder}/source-{file}.rs")
}

/// What another device has to do so that all of these files are on the server.
pub fn everything(files: usize) -> Batch {
    let create = |id: usize, parent: usize, name: &str, kind| {
        let [id, parent] = [id, parent].map(|id| FileId(id as u128));
        let name = name.into();
        let op = Op::Create {
            id,
            parent,
            name,
            kind,
        };
        (op, Vec::new())
    };
    let empty = Kind::File(Content(blake3::hash(b"").into()));
    let mut batch = Batch::new();
    let (mut topmost, mut folder) = (0, 0);
    for file in 0..files {
        let path = path(file);
        let names: Vec<_> = path.split('/').collect();
        if file % (FILES_PER_FOLDER * FOLDERS_PER_FOLDER) == 0 {
            topmost = batch.len() + 1;
            batch.push(create(topmost, 0, names[0], Kind::Folder));
        }
        if file % FILES_PER_FOLDER == 0 {
            folder = batch.len() + 1;
            batch.push(create(folder, topmost, names[1], Kind::Folder));
        }
        batch.push(create(batch.len() + 1, folder, names[2], empty));
    }
    batch
}

/// Causes more events than the system keeps, without changing anything. Then nobody knows what happened,
/// so the device has to look at every file.
pub fn drop_events(synced: &Path) {
    let limit = fs::read_to_string("/proc/sys/fs/inotify/max_queued_events").unwrap();
    let limit: usize = limit.trim().parse().unwrap();
    // The same event twice in a row counts as one.
    let paths = [0, 1].map(|file| synced.join(path(file)));
    let mode = fs::metadata(&paths[0]).unwrap().permissions().mode();
    for number in 0..=limit {
        fs::set_permissions(&paths[number % 2], fs::Permissions::from_mode(mode)).unwrap();
    }
}
