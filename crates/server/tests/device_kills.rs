//! Kills a device at each of its writes, or lets the write fail, and starts it again. Whatever its
//! user and others did before must end as if nothing had happened.

mod common;
#[path = "common/strace.rs"]
mod strace;

use std::{
    collections::BTreeMap,
    env, fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::atomic::{AtomicUsize, Ordering},
};

use blake3::Hash;
use client::{Device, Remote};
use common::{PASSWORD, Process, STARTING, create_account, empty_folder, spawn};

/// Set in the process that is killed: the folder of the device, the address of the server, the number
/// of the device and its token, and then the names of files that its user creates later.
const DEVICE: &str = "KILLED_DEVICE";

type Login = (i64, [u8; 32]);

/// Every path with its bytes, or none if it is a folder.
type Files = BTreeMap<String, Option<String>>;

fn open(folder: &Path, url: &str, (number, token): &Login) -> Device {
    let server = Remote::new(url, token);
    // Otherwise a new process may still have a copy of the lock from the last time.
    let _starting = STARTING.lock();
    Device::open(
        &folder.join("state"),
        &folder.join("synced"),
        server,
        *number,
    )
    .unwrap()
}

/// The process that is killed.
fn run(device: &str) {
    let args: Vec<_> = device.split(' ').collect();
    let [folder, url, number, token, ref later @ ..] = args[..] else {
        panic!("{args:?}");
    };
    let token = *Hash::from_hex(token).unwrap().as_bytes();
    let mut device = open(folder.as_ref(), url, &(number.parse().unwrap(), token));
    // The same process goes on after an error, for example when the disk is no longer full.
    device.sync().or_else(|_| device.sync()).unwrap();
    for name in later {
        write(folder.as_ref(), name, name);
        device.sync().unwrap();
    }
}

/// The user saves a file, and nobody else makes sure that it is safely on the disk. If the device
/// recorded it before that, a power failure would look like a deletion.
fn check_files_are_safe_before_they_count(folder: &Path, url: &str, (number, token): &Login) {
    fs::create_dir_all(folder.join("synced")).unwrap();
    let token = Hash::from_bytes(*token);
    let device = format!("{} {url} {number} {token} later", folder.display());
    let trace = folder.with_extension("trace");
    let calls = strace::WRITES;
    assert!(strace::strace(&trace, calls, &[], DEVICE, device.as_ref()));
    let trace = fs::read_to_string(trace).unwrap();
    let (_, after) = trace.split_once("/synced/later>").expect("it is written");
    let (before, _) = after.split_once("/state-wal>").expect("it is recorded");
    let is_sync = |line: &str| line.starts_with("syncfs(") && line.contains("/synced>");
    assert!(before.lines().any(is_sync), "{trace}");
}

fn write(folder: &Path, path: &str, bytes: &str) {
    fs::write(folder.join("synced").join(path), bytes).unwrap();
}

fn rename(folder: &Path, old: &str, new: &str) {
    let folder = folder.join("synced");
    fs::rename(folder.join(old), folder.join(new)).unwrap();
}

fn files(folder: &Path) -> Files {
    fn visit(folder: &Path, within: &str, files: &mut Files) {
        for entry in fs::read_dir(folder).unwrap().map(Result::unwrap) {
            let path = format!("{within}{}", entry.file_name().display());
            if entry.file_type().unwrap().is_dir() {
                visit(&entry.path(), &format!("{path}/"), files);
                files.insert(path, None);
            } else {
                files.insert(path, Some(fs::read_to_string(entry.path()).unwrap()));
            }
        }
    }
    let mut files = Files::new();
    visit(&folder.join("synced"), "", &mut files);
    files
}

fn copy(from: &Path, to: &Path) {
    let copied = spawn(Command::new("cp").arg("-r").args([from, to])).wait();
    assert!(copied.unwrap().success());
}

/// Two devices have the same files, and then both users change some. The first one syncs with these
/// arguments for strace. Returns whether that succeeded, and what both have in the end.
fn history(folder: &Path, logins: &[Login; 2], args: &[&str]) -> (bool, Files) {
    let _ = fs::remove_dir_all(folder);
    let template = folder.with_file_name("template");
    copy(&template, folder);
    let process = Process::start(folder);
    let url = process.url();
    let folders: [PathBuf; 2] = ["first", "second"].map(|name| folder.join(name));
    let [first, second] = &folders;
    folders
        .iter()
        .for_each(|folder| fs::create_dir_all(folder.join("synced/d")).unwrap());
    fs::remove_dir(second.join("synced/d")).unwrap();
    for name in [
        "edited here",
        "edited there",
        "edited.both",
        "moved here",
        "moved there",
        "deleted here",
        "deleted there",
        "swapped",
        "swapped too",
        "d/in a folder",
    ] {
        write(first, name, name);
    }
    open(first, &url, &logins[0]).sync().unwrap();
    let mut other = open(second, &url, &logins[1]);
    other.sync().unwrap();

    write(second, "edited there", "2");
    write(second, "edited.both", "second");
    rename(second, "moved there", "d/moved there");
    fs::remove_file(second.join("synced/deleted there")).unwrap();
    fs::create_dir(second.join("synced/cache")).unwrap();
    write(second, "cache/there", "new there");
    write(second, "new", "second new");
    other.sync().unwrap();

    write(first, "edited here", "1");
    write(first, "edited.both", "first");
    rename(first, "moved here", "d/moved here");
    fs::remove_file(first.join("synced/deleted here")).unwrap();
    rename(first, "swapped", "x");
    rename(first, "swapped too", "swapped");
    rename(first, "x", "swapped too");
    // The folder of the others becomes the same as this one, but what is in here stays ignored.
    write(first, ".gitignore", "cache");
    fs::create_dir(first.join("synced/cache")).unwrap();
    write(first, "cache/here", "new here");
    write(first, "new", "first new");

    let token = Hash::from_bytes(logins[0].1);
    let device = format!("{} {url} {} {token}", first.display(), logins[0].0);
    let trace = folder.with_extension("trace");
    let calls = format!("{},?sendto", strace::WRITES);
    let mut command = strace::command(&trace, &calls, args, DEVICE, device.as_ref());
    // What it says when it is killed is no news.
    let mut process = spawn(command.stdout(Stdio::null()).stderr(Stdio::null()));
    let is_done = process.wait().unwrap().success();

    let mut device = open(first, &url, &logins[0]);
    device.sync().unwrap();
    other.sync().unwrap();
    // Nothing is left to do.
    device.sync().unwrap();
    let [mut found, others] = folders.each_ref().map(|folder| files(folder));
    let ignored = found.remove("cache/here");
    assert_eq!(ignored, Some(Some("new here".into())));
    assert_eq!(found, others);
    (is_done, found)
}

fn main() {
    if !cfg!(target_os = "linux") {
        println!("skipped, because there is no strace");
        return;
    }
    if let Ok(device) = env::var(DEVICE) {
        return run(&device);
    }
    let folder = empty_folder("device-kills");
    let template = folder.join("template");
    fs::create_dir(&template).unwrap();
    create_account(&template, "ada");
    let process = Process::start(&template);
    let login = |name| client::login(&process.url(), "ada", PASSWORD, name).unwrap();
    let logins = ["first", "second"].map(login);
    // So that the account has its folder and the copies are quick to start.
    for (_, token) in &logins {
        let server = Remote::new(&process.url(), token);
        assert!(server.sync(1, 0, &Vec::new()).unwrap().is_empty());
    }
    drop(process);

    let safe = folder.join("safe");
    copy(&template, &safe);
    let process = Process::start(&safe);
    check_files_are_safe_before_they_count(&safe.join("first"), &process.url(), &logins[0]);
    drop(process);

    let (is_done, found) = history(&folder.join("0"), &logins, &[]);
    assert!(is_done);
    let expected = [
        (".cloud-unfinished", None),
        (".cloud-unfinished/complete", None),
        (".gitignore", Some("cache")),
        ("cache", None),
        ("cache/there", Some("new there")),
        ("d", None),
        ("d/in a folder", Some("d/in a folder")),
        ("d/moved here", Some("moved here")),
        ("d/moved there", Some("moved there")),
        ("edited here", Some("1")),
        ("edited there", Some("2")),
        ("edited (conflict).both", Some("first")),
        ("edited.both", Some("second")),
        ("new", Some("second new")),
        ("new (conflict)", Some("first new")),
        ("swapped", Some("swapped too")),
        ("swapped too", Some("swapped")),
    ];
    let expected = expected.map(|(path, bytes)| (path.into(), bytes.map(String::from)));
    let expected = Files::from(expected);
    assert_eq!(found, expected);

    let counts = strace::count(&folder.join("0.trace"));
    for call in ["pwrite64", "fsync", "syncfs", "renameat2", "sendto"] {
        assert!(counts.contains_key(call), "no {call} in {counts:?}");
    }
    let [kills, survived] = [const { AtomicUsize::new(0) }; 2];
    strace::try_all(&counts, |thread, fault| {
        let folder = folder.join(format!("{}", thread + 1));
        let (is_done, found) = history(&folder, &logins, &["-e", fault]);
        assert_eq!(found, expected);
        if fault.contains("KILL") {
            kills.fetch_add(1, Ordering::Relaxed);
            survived.fetch_add(is_done.into(), Ordering::Relaxed);
        }
    });
    // Ids are random, so not every history has the same order and as many writes.
    let [kills, survived] = [kills, survived].map(AtomicUsize::into_inner);
    assert!(survived * 10 < kills, "{survived} of {kills} survived");
}
