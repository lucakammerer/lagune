//! Kills a device at each of its writes, or lets the write fail, and starts it again. Whatever its
//! user and others did before must end as if nothing had happened.

mod common;
#[path = "common/disk.rs"]
mod disk;
#[path = "common/lock.rs"]
mod lock;
#[path = "common/strace.rs"]
mod strace;

use std::{
    collections::BTreeMap,
    env, fs, panic,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::atomic::{AtomicUsize, Ordering},
    thread,
};

use blake3::Hash;
use client::{Device, Remote};
use common::{PASSWORD, Process, create_account, empty_folder};
use disk::Disk;
use lock::wait_for_lock;
use protocol::Cursor;
use rusqlite::Connection;

/// Set in the process that is killed: the folder of the device, the address of the server, the number
/// of the device and its token, and then the names of files that its user creates later.
const DEVICE: &str = "KILLED_DEVICE";

type Login = (i64, [u8; 32]);

/// Every path with its bytes, or none if it is a folder.
type Files = BTreeMap<String, Option<String>>;

fn open(folder: &Path, url: &str, (number, token): &Login) -> Device {
    let server = Remote::new(url, token);
    let [state, synced] = ["state/known", "synced"].map(|name| folder.join(name));
    wait_for_lock(|| Device::open(&state, &synced, server.clone(), *number)).unwrap()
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
    for name in ["state", "synced"] {
        fs::create_dir_all(folder.join(name)).unwrap();
    }
    let token = Hash::from_bytes(*token);
    let device = format!("{} {url} {number} {token} later", folder.display());
    let trace = folder.with_extension("trace");
    let calls = strace::WRITES;
    assert!(strace::strace(&trace, calls, &[], DEVICE, device.as_ref()));
    let trace = fs::read_to_string(trace).unwrap();
    let (_, after) = trace.split_once("/synced/later>").expect("it is written");
    let (before, _) = after.split_once("/known-wal>").expect("it is recorded");
    let is_sync = |line: &str| line.starts_with("syncfs(") && line.contains("/synced>");
    assert!(before.lines().any(is_sync), "{trace}");
}

/// The disk cannot read one new file any more, from its first read on or from a later one: while its
/// chunks are looked for or while they are sent. All others get to the server in the end.
///
/// The device syncs twice here. So this does not show that an error while a file is sent leaves out only
/// that file: if it ended the whole sync, the next one would find it while it looks for the chunks.
fn check_what_cannot_be_read_holds_up_nothing(folder: &Path, logins: &[Login; 2]) {
    let folders = ["first", "second"].map(|name| folder.join(name));
    let [first, second] = &folders;
    for step in 1.. {
        let process = copy_of_template(folder);
        for folder in &folders {
            for name in ["state", "synced"] {
                fs::create_dir_all(folder.join(name)).unwrap();
            }
        }
        // Ids are random, so some of them come after it.
        for number in 0..30 {
            write(first, &number.to_string(), "good");
        }
        write(first, "bad", "bad");
        let (number, token) = &logins[0];
        let token = Hash::from_bytes(*token);
        let device = format!("{} {} {number} {token}", first.display(), process.url());
        let path = first.join("synced/bad").display().to_string();
        let fault = format!("inject=read:error=EIO:when={step}+");
        let args = ["-P", &path, "-e", &fault];
        let trace = folder.with_extension("trace");
        strace::strace(&trace, "read", &args, DEVICE, device.as_ref());
        let is_done = !fs::read_to_string(trace).unwrap().contains("(INJECTED)");

        let mut other = open(second, &process.url(), &logins[1]);
        other.sync().unwrap();
        let [mut found, mut expected] = [second, first].map(|folder| files(folder));
        if is_done {
            assert_eq!(found, expected);
            assert!(step > 3, "it was read only {step} times");
            return;
        }
        for files in [&mut found, &mut expected] {
            files.remove("bad");
        }
        assert_eq!(found, expected, "{fault}");
    }
}

/// The device is killed when it is about to give `.env` a conflict name. Its user makes a rule for that name and
/// gives it to the file before the device starts again. That was planned, but the rule counts.
fn check_a_planned_name_follows_the_rules(folder: &Path, logins: &[Login; 2]) {
    let folders = ["first", "second"].map(|name| folder.join(name));
    let [first, second] = &folders;
    for step in 1.. {
        let process = copy_of_template(folder);
        for folder in &folders {
            for name in ["state", "synced"] {
                fs::create_dir_all(folder.join(name)).unwrap();
            }
        }
        let mut other = open(second, &process.url(), &logins[1]);
        write(second, ".env", "shared");
        other.sync().unwrap();
        write(first, ".env", "secret");
        let (number, token) = &logins[0];
        let token = Hash::from_bytes(*token);
        let device = format!("{} {} {number} {token}", first.display(), process.url());
        let fault = format!("inject=renameat2:error=EPERM:signal=KILL:when={step}");
        let trace = folder.with_extension("trace");
        let is_done = strace::strace(
            &trace,
            "renameat2",
            &["-e", &fault],
            DEVICE,
            device.as_ref(),
        );
        assert!(!is_done, "it never makes room");
        let trace = fs::read_to_string(trace).unwrap();
        if !trace.contains("(conflict)") {
            continue;
        }
        write(first, ".gitignore", ".env*");
        rename(first, ".env", ".env (conflict)");
        let mut device = open(first, &process.url(), &logins[0]);
        device.sync().unwrap();
        other.sync().unwrap();
        let [found, others] = folders.each_ref().map(|folder| files(folder));
        assert_eq!(found[".env (conflict)"].as_deref(), Some("secret"));
        assert_eq!(found[".env"].as_deref(), Some("shared"));
        assert_eq!(others[".gitignore"].as_deref(), Some(".env*"));
        assert_eq!(others.get(".env (conflict)"), None, "it was sent");
        return;
    }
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

/// As many programs save, so that nobody ever finds half a file.
fn save_as_new_file(folder: &Path, path: &str, bytes: &str) {
    write(folder, "unfinished", bytes);
    rename(folder, "unfinished", path);
}

fn copy(from: &Path, to: &Path) {
    let copied = Command::new("cp")
        .arg("-r")
        .args([from, to])
        .spawn()
        .unwrap()
        .wait();
    assert!(copied.unwrap().success());
}

/// A copy of the server with both devices, on which nobody has synced anything yet.
fn copy_of_template(folder: &Path) -> Process {
    let _ = fs::remove_dir_all(folder);
    let template = folder.with_file_name("template");
    copy(&template, folder);
    Process::start(folder)
}

/// Starts this program again as `device`. If `fault` is not empty, it says what happens there: for strace, or on
/// macOS for the device itself.
fn command(trace: &Path, fault: &str, device: &str) -> Command {
    if cfg!(target_os = "macos") {
        let mut command = Command::new(env::current_exe().unwrap());
        command.env(DEVICE, device).env("LAGUNE_STEP", fault);
        return command;
    }
    let calls = format!("{},?sendto", strace::WRITES);
    let args = if fault.is_empty() {
        vec![]
    } else {
        vec!["-e", fault]
    };
    strace::command(trace, &calls, &args, DEVICE, device.as_ref())
}

/// Two devices have the same files, and then both users change some. The first one syncs with this `fault`.
/// Returns whether that succeeded, and what both have in the end.
fn history(folder: &Path, logins: &[Login; 2], fault: &str) -> (bool, Files) {
    let process = copy_of_template(folder);
    let url = process.url();
    let folders: [PathBuf; 2] = ["first", "second"].map(|name| folder.join(name));
    let [first, second] = &folders;
    folders
        .iter()
        .for_each(|folder| fs::create_dir_all(folder.join("state")).unwrap());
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
        "saved here",
        "saved there",
        "saved with a backup",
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
    save_as_new_file(second, "saved there", "4");
    other.sync().unwrap();

    write(first, "edited here", "1");
    write(first, "edited.both", "first");
    rename(first, "moved here", "d/moved here");
    fs::remove_file(first.join("synced/deleted here")).unwrap();
    rename(first, "swapped", "x");
    rename(first, "swapped too", "swapped");
    rename(first, "x", "swapped too");
    save_as_new_file(first, "saved here", "3");
    rename(first, "saved with a backup", "backup");
    write(first, "saved with a backup", "5");
    // The folder of the others becomes the same as this one, but what is in here stays ignored.
    write(first, ".gitignore", "cache");
    fs::create_dir(first.join("synced/cache")).unwrap();
    write(first, "cache/here", "new here");
    write(first, "new", "first new");

    let token = Hash::from_bytes(logins[0].1);
    let device = format!("{} {url} {} {token}", first.display(), logins[0].0);
    let trace = folder.with_extension("trace");
    let mut command = command(&trace, fault, &device);
    // What it says when it is killed is no news.
    let mut process = command
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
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

/// The number of the last request that a device in this folder knows after a restart.
fn last_number(state: &Path) -> i64 {
    let database = Connection::open(state.join("known")).unwrap();
    let query = "SELECT value FROM state WHERE part = 0 AND key = CAST('sent' AS BLOB)";
    let sent = database.query_row(query, (), |row| row.get::<_, Vec<u8>>(0));
    // There may be no table yet.
    sent.map_or(0, |sent| protocol::decode(&sent).unwrap())
}

/// A sync of the disk fails or is cut off by a kill, and later the power fails. Whenever the server
/// had a request, its number must be safe, and with it everything else that was stored until then. It is
/// higher than that of the request before.
fn check_power(folder: &Path, login: &Login, fault: &str) {
    let process = copy_of_template(folder);
    let first = folder.join("first");
    let state = first.join("state");
    for name in ["state", "synced"] {
        fs::create_dir_all(first.join(name)).unwrap();
    }
    write(&first, "a", "a");
    let token = Hash::from_bytes(login.1);
    let device = format!("{} {} {} {token}", first.display(), process.url(), login.0);
    let calls = format!("openat,{},?sendto", strace::WRITES);
    let file = folder.with_extension("trace");
    let start = |args: &[&str]| {
        let args = [&["-xx", "-s", "1000000"], args].concat();
        let is_done = strace::strace(&file, &calls, &args, DEVICE, device.as_ref());
        (is_done, fs::read_to_string(&file).unwrap())
    };
    let (is_done, mut trace) = start(&["-e", fault]);
    if !is_done {
        let (is_done, more) = start(&[]);
        assert!(is_done);
        trace += &more;
    }
    let request: String = b"POST /sync".map(|byte| format!("\\x{byte:02x}")).concat();
    let mut disk = Disk::default();
    let (mut requests, mut last) = (0, 0);
    let copy = folder.join("copy");
    for line in trace.lines() {
        disk.follow(&state, line);
        if line.starts_with("sendto(") && line.contains(&request) {
            requests += 1;
            disk.after_power_failure(&copy, || false);
            let known = last_number(&copy);
            assert!(known > last, "request {requests}, but {known} is safe");
            last = known;
        }
    }
    assert!(requests > 1, "{requests} requests");
}

/// What only strace can see or do.
fn check_single_calls(folder: &Path, logins: &[Login; 2]) {
    let safe = folder.join("safe");
    let process = copy_of_template(&safe);
    check_files_are_safe_before_they_count(&safe.join("first"), &process.url(), &logins[0]);
    drop(process);
    check_a_planned_name_follows_the_rules(&folder.join("planned"), logins);
    check_what_cannot_be_read_holds_up_nothing(&folder.join("unreadable"), logins);

    // The first ones are those in which the state is created.
    let faults = (1..=16)
        .flat_map(|step| ["signal=KILL", "error=EIO"].map(|fault| (fault, step)))
        .map(|(fault, step)| format!("inject=fsync:{fault}:when={step}"));
    let faults: Vec<_> = faults.collect();
    thread::scope(|scope| {
        for thread in 0..4 {
            let folder = folder.join(format!("power-{thread}"));
            let (faults, login) = (faults.iter().skip(thread).step_by(4), &logins[0]);
            scope.spawn(move || {
                for fault in faults {
                    let result = panic::catch_unwind(|| check_power(&folder, login, fault));
                    assert!(result.is_ok(), "failed with a power failure after {fault}");
                }
            });
        }
    });
}

/// macOS has no strace, so the device itself fails or ends before one of the calls with which it changes the
/// disk, see `steps.rs`. What SQLite does within a commit is not among them.
fn check_steps(folder: &Path, logins: &[Login; 2], expected: &Files) {
    let last = AtomicUsize::new(usize::MAX);
    thread::scope(|scope| {
        for thread in 0..4 {
            let (folder, last) = (folder.join(format!("{}", thread + 1)), &last);
            scope.spawn(move || {
                for step in (1 + thread..).step_by(4) {
                    if step > last.load(Ordering::Relaxed) {
                        return;
                    }
                    for fault in ["full", "kill"].map(|fault| format!("{fault} {step}")) {
                        let run = || history(&folder, logins, &fault);
                        let result = panic::catch_unwind(run);
                        let (is_done, found) = result.expect(&fault);
                        assert_eq!(found, *expected, "{fault}");
                        if is_done && fault.starts_with("kill") {
                            last.fetch_min(step, Ordering::Relaxed);
                        }
                    }
                }
            });
        }
    });
    let last = last.into_inner();
    assert!(last > 50, "there are only {last} steps");
}

fn main() {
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
        assert!(
            server
                .sync(1, Cursor::START, &Vec::new())
                .unwrap()
                .is_empty()
        );
    }
    drop(process);

    if cfg!(target_os = "linux") {
        check_single_calls(&folder, &logins);
    }

    let (is_done, found) = history(&folder.join("0"), &logins, "");
    assert!(is_done);
    let expected = [
        (".cloud-unfinished", None),
        (".cloud-unfinished/complete", None),
        (".gitignore", Some("cache")),
        ("backup", Some("saved with a backup")),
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
        ("saved here", Some("3")),
        ("saved there", Some("4")),
        ("saved with a backup", Some("5")),
        ("swapped", Some("swapped too")),
        ("swapped too", Some("swapped")),
    ];
    let expected = expected.map(|(path, bytes)| (path.into(), bytes.map(String::from)));
    let expected = Files::from(expected);
    assert_eq!(found, expected);

    if cfg!(target_os = "macos") {
        return check_steps(&folder, &logins, &expected);
    }
    let counts = strace::count(&folder.join("0.trace"));
    for call in ["pwrite64", "fsync", "syncfs", "renameat2", "sendto"] {
        assert!(counts.contains_key(call), "no {call} in {counts:?}");
    }
    let [kills, survived] = [const { AtomicUsize::new(0) }; 2];
    strace::try_all(&counts, |thread, fault| {
        let folder = folder.join(format!("{}", thread + 1));
        let (is_done, found) = history(&folder, &logins, fault);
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
