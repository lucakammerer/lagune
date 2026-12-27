//! A device that keeps 700,000 small files in sync has to stay within the limits of SPEC.md:
//!
//! `cargo bench -p server --bench many_files -- FOLDER [FILES]`
//!
//! `FOLDER` has to be on a disk that has room for that many files, for example `/dev/shm`. A folder for
//! them is created there, and deleted in the end. The files are empty, because this is not about reading
//! them. What the device and the server store goes to the target folder. Most of the time is spent on the
//! first sync.

#[path = "../tests/common/mod.rs"]
mod common;

use std::{
    env, fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

use client::{Device, Pace, Remote};
use common::{PASSWORD, Process, create_account, empty_folder};
use engine::{Content, FileId, Kind, Op};
use protocol::{Batch, Cursor};

const FILES: usize = 700_000;
const FILES_PER_FOLDER: usize = 50;
const FOLDERS_PER_FOLDER: usize = 100;

const LONGEST_SCAN: Duration = Duration::from_secs(10);
const LONGEST_WAY: Duration = Duration::from_secs(2);

fn main() {
    let mut args = env::args().skip(1).filter(|arg| arg != "--bench");
    let disk = PathBuf::from(args.next().expect("which folder has room for the files?"));
    let files = args.next().map_or(FILES, |files| files.parse().unwrap());
    let synced = disk.join("cloud-many-files");
    let _ = fs::remove_dir_all(&synced);
    fs::create_dir(&synced).unwrap();
    measure(&synced, files);
    fs::remove_dir_all(synced).unwrap();
}

fn measure(synced: &Path, files: usize) {
    let folder = empty_folder("many-files");
    let server = folder.join("server");
    fs::create_dir(&server).unwrap();
    create_account(&server, "ada");
    let server = Process::start(&server);
    let login = |name| client::login(&server.url(), "ada", PASSWORD, name).unwrap();
    let ((_, token), (number, own_token)) = (login("another"), login("this"));
    let another = Remote::new(&server.url(), &token);
    let open = || {
        let server = Remote::new(&server.url(), &own_token);
        Device::open(&folder.join("state"), synced, server, number).unwrap()
    };

    let mut cursor = Cursor::START;
    for entry in another.sync(1, cursor, &everything(files)).unwrap() {
        cursor = cursor.after(&entry);
    }
    report("first sync", None, || open().sync().unwrap());

    let mut device = open();
    report("start, which reads every file", None, || {
        device.sync().unwrap();
    });
    report("scan with no changes", Some(LONGEST_SCAN), || {
        device.sync().unwrap();
    });
    drop_events(synced);
    report(
        "the same if events were dropped",
        Some(LONGEST_SCAN),
        || {
            device.sync().unwrap();
        },
    );

    let pace = Pace {
        scan: Duration::from_secs(10),
        verification: Duration::from_secs(24 * 60 * 60),
    };
    let (sender, syncs) = mpsc::channel();
    thread::spawn(move || {
        device.keep_synced(&pace, &mut |_, result| {
            if result.is_some() {
                let _ = sender.send(());
            }
        })
    });
    syncs.recv().unwrap();
    for number in 1..=10 {
        // At another moment each time, also before the device rests again.
        thread::sleep(Duration::from_millis(200 * number));
        let path = synced.join(path(files / 2 + number as usize));
        report(
            "one changed file is on the server",
            Some(LONGEST_WAY),
            || {
                fs::write(path, number.to_string()).unwrap();
                loop {
                    let entries = another.sync(1 + number as i64, cursor, &Batch::new());
                    let entries = entries.unwrap();
                    let [entry] = &entries[..] else {
                        assert!(entries.is_empty(), "{entries:?}");
                        thread::sleep(Duration::from_millis(5));
                        continue;
                    };
                    assert!(matches!(entry, (_, Op::Edit { .. })), "{entry:?}");
                    cursor = cursor.after(entry);
                    return;
                }
            },
        );
    }
    // The device still runs, but has nothing to do.
    drop(server);
    fs::remove_dir_all(folder).unwrap();
}

fn report(what: &str, longest: Option<Duration>, act: impl FnOnce()) {
    let start = Instant::now();
    act();
    let elapsed = start.elapsed();
    println!("{what}: {elapsed:.2?}");
    assert!(
        longest.is_none_or(|longest| elapsed < longest),
        "that is too long"
    );
}

/// The file with this number, in one of the folders in one of the topmost folders.
fn path(file: usize) -> String {
    let folder = file / FILES_PER_FOLDER;
    let topmost = folder / FOLDERS_PER_FOLDER;
    format!("library-{topmost}/module-{folder}/source-{file}.rs")
}

/// What another device has to do so that all of these files are on the server.
fn everything(files: usize) -> Batch {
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
fn drop_events(synced: &Path) {
    let limit = fs::read_to_string("/proc/sys/fs/inotify/max_queued_events").unwrap();
    let limit: usize = limit.trim().parse().unwrap();
    // The same event twice in a row counts as one.
    let paths = [0, 1].map(|file| synced.join(path(file)));
    let mode = fs::metadata(&paths[0]).unwrap().permissions().mode();
    for number in 0..=limit {
        fs::set_permissions(&paths[number % 2], fs::Permissions::from_mode(mode)).unwrap();
    }
}
