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
#[path = "../tests/common/many_files.rs"]
mod many_files;

use std::{
    env, fs,
    io::{BufRead, BufReader},
    mem,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

use client::{Device, Pace, Remote};
use common::{PASSWORD, Process, create_account, empty_folder};
use engine::Op;
use many_files::{drop_events, everything, path};
use protocol::{Batch, Cursor};

const FILES: usize = 700_000;

const LONGEST_SCAN: Duration = Duration::from_secs(10);
const LONGEST_WAY: Duration = Duration::from_secs(2);
/// In bytes, for the whole process of the device.
const MOST_MEMORY: usize = 300_000_000;

/// How many files are new for the first syncs. All at once would need more memory than SPEC.md is about.
const AT_ONCE: usize = 50_000;

/// The first argument of a process that is only the device, so that nothing else counts as its memory.
const FIRST_SYNC: &str = "first-sync";
const LATER: &str = "later";
/// What it says when it keeps the folder in sync from now on.
const READY: &str = "ready";

fn main() {
    let args: Vec<_> = env::args().skip(1).filter(|arg| arg != "--bench").collect();
    match &args.iter().map(|arg| &**arg).collect::<Vec<_>>()[..] {
        [FIRST_SYNC, state, synced, url] => {
            let mut device = open(state, synced, url);
            report("first sync", None, || device.sync().unwrap());
        }
        [LATER, state, synced, url] => run(state, synced, url),
        [disk, files @ ..] => {
            let files = files.first().map_or(FILES, |files| files.parse().unwrap());
            let synced = Path::new(disk).join("cloud-many-files");
            let _ = fs::remove_dir_all(&synced);
            fs::create_dir(&synced).unwrap();
            measure(&synced, files);
            fs::remove_dir_all(synced).unwrap();
        }
        [] => panic!("which folder has room for the files?"),
    }
}

/// Where the number of the device and its token are.
fn login_file(state: &Path) -> PathBuf {
    state.with_extension("login")
}

fn open(state: &str, synced: &str, url: &str) -> Device {
    let state = Path::new(state);
    let (number, token) = protocol::decode(&fs::read(login_file(state)).unwrap()).unwrap();
    Device::open(state, synced.as_ref(), Remote::new(url, &token), number).unwrap()
}

/// Everything that a device does after its first sync, until it is killed.
fn run(state: &str, synced: &str, url: &str) {
    let mut device = open(state, synced, url);
    report("start, which reads every file", None, || {
        device.sync().unwrap();
    });
    check_memory("self");
    report("scan with no changes", Some(LONGEST_SCAN), || {
        device.sync().unwrap();
    });
    drop_events(synced.as_ref());
    report(
        "the same if events were dropped",
        Some(LONGEST_SCAN),
        || device.sync().unwrap(),
    );
    check_memory("self");

    let pace = Pace {
        scan: Duration::from_secs(10),
        verification: Duration::from_secs(24 * 60 * 60),
    };
    let mut is_ready = false;
    device.keep_synced(&pace, &mut |_, result| {
        if result.is_some() && !is_ready {
            println!("{READY}");
            is_ready = true;
        }
    });
}

/// Killed when it is dropped, whatever happens.
struct Running(Child);

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn measure(synced: &Path, files: usize) {
    let folder = empty_folder("many-files");
    let server = folder.join("server");
    fs::create_dir(&server).unwrap();
    create_account(&server, "ada");
    let server = Process::start(&server);
    let login = |name| client::login(&server.url(), "ada", PASSWORD, name).unwrap();
    let ((_, token), own) = (login("another"), login("this"));
    let state = folder.join("state");
    fs::write(login_file(&state), protocol::encode(&own)).unwrap();
    let another = Remote::new(&server.url(), &token);

    let device = |what| {
        let mut command = Command::new(env::current_exe().unwrap());
        command.arg(what).args([&state, synced]).arg(server.url());
        command
    };
    let mut cursor = Cursor::START;
    let mut requests = 0;
    let mut left = everything(files);
    while !left.is_empty() {
        let later = left.split_off(left.len().min(AT_ONCE));
        let batch = mem::replace(&mut left, later);
        requests += 1;
        for entry in another.sync(requests, cursor, &batch).unwrap() {
            cursor = cursor.after(&entry);
        }
        drop(batch);
        assert!(device(FIRST_SYNC).status().unwrap().success());
    }

    let later = device(LATER).stdout(Stdio::piped()).spawn().unwrap();
    let mut later = Running(later);
    let lines = BufReader::new(later.0.stdout.take().unwrap()).lines();
    let mut lines = lines.map(Result::unwrap);
    loop {
        match lines.next().expect("the device failed") {
            line if line == READY => break,
            line => println!("{line}"),
        }
    }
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
                    let entries = another.sync(requests + number as i64, cursor, &Batch::new());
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
    check_memory(&later.0.id().to_string());
    drop((later, server));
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

/// The most that the process has needed since it started.
fn check_memory(process: &str) {
    let status = fs::read_to_string(format!("/proc/{process}/status")).unwrap();
    let most = status.lines().find_map(|line| line.strip_prefix("VmHWM:"));
    let most = most.unwrap().trim().strip_suffix(" kB").unwrap();
    let most = most.parse::<usize>().unwrap() * 1024;
    println!("most memory until now: {} MB", most / 1_000_000);
    assert!(most < MOST_MEMORY, "that is too much");
}
