//! A device that keeps 700,000 small files in sync has to stay within the limits of SPEC.md:
//!
//! `cargo bench -p server --bench many_files -- FOLDER LAGUNE [FILES]`
//!
//! `FOLDER` has to be on a disk that has room for that many files, for example `/dev/shm`. A folder for
//! them is created there, and deleted in the end. The files are empty, because this is not about reading
//! them. `LAGUNE` is the program that syncs them, with its whole path. What it and the server store goes to
//! the target folder. Most of the time is spent on the first sync.

#[path = "../tests/common/mod.rs"]
mod common;
#[path = "../tests/common/many_files.rs"]
mod many_files;

use std::{
    env, fs,
    io::{BufRead, BufReader, Read, Write},
    mem,
    os::unix::fs::MetadataExt,
    path::Path,
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use client::Remote;
use common::{PASSWORD, Process, create_account, empty_folder};
use engine::Op;
use many_files::{drop_events, everything, path};
use protocol::{Batch, Cursor};
use rustix::process::{Pid, Signal, kill_process};

const FILES: usize = 700_000;

const LONGEST_SCAN: Duration = Duration::from_secs(10);
const LONGEST_WAY: Duration = Duration::from_secs(2);
/// In bytes, for the whole process of the device.
const MOST_MEMORY: usize = 300_000_000;

/// How many files are new for the first syncs. All at once would need more memory than SPEC.md is about.
const AT_ONCE: usize = 50_000;

fn main() {
    let args: Vec<_> = env::args().skip(1).filter(|arg| arg != "--bench").collect();
    let [disk, lagune, files @ ..] = &args[..] else {
        panic!("which folder has room for the files, and where is `lagune`?");
    };
    let files = files.first().map_or(FILES, |files| files.parse().unwrap());
    let synced = Path::new(disk).join("cloud-many-files");
    let _ = fs::remove_dir_all(&synced);
    fs::create_dir(&synced).unwrap();
    let is_within_limits = measure(&synced, lagune, files);
    fs::remove_dir_all(synced).unwrap();
    assert!(is_within_limits, "that is more than SPEC.md allows");
}

/// `lagune sync`, killed when it is dropped, whatever happens.
struct Running(Child);

impl Running {
    /// Returns when everything is synced.
    fn start(mut lagune: Command, synced: &Path) -> Self {
        lagune.arg("sync").arg(synced).stderr(Stdio::piped());
        let mut running = Self(lagune.spawn().unwrap());
        let mut line = String::new();
        let stderr = running.0.stderr.as_mut().unwrap();
        BufReader::new(stderr).read_line(&mut line).unwrap();
        assert_eq!(line, "synced\n");
        running
    }

    /// Fails with what it said last if it has ended. Otherwise this would wait for it for ever.
    fn check_runs(&mut self) {
        if let Some(status) = self.0.try_wait().unwrap() {
            let mut said = String::new();
            let stderr = self.0.stderr.as_mut().unwrap();
            stderr.read_to_string(&mut said).unwrap();
            panic!("`lagune sync` ended with {status}: {said}");
        }
    }

    fn signal(&self, signal: Signal) {
        kill_process(Pid::from_child(&self.0), signal).unwrap();
    }

    /// In bytes, the most that it has needed since it started.
    fn memory(&self) -> usize {
        let status = fs::read_to_string(format!("/proc/{}/status", self.0.id())).unwrap();
        let most = status.lines().find_map(|line| line.strip_prefix("VmHWM:"));
        let most = most.unwrap().trim().strip_suffix(" kB").unwrap();
        most.parse::<usize>().unwrap() * 1024
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// How long the first sync of `device` takes that begins after `since`. It must find nothing to do.
/// `lagune sync` gives the file for `lagune status` the time when it began as its date, and does so when it
/// ends.
fn next_sync(device: &mut Running, status: &Path, since: SystemTime) -> Duration {
    loop {
        device.check_runs();
        let file = fs::metadata(status).unwrap();
        let began = file.modified().unwrap();
        if began > since {
            let ended = Duration::new(file.ctime() as u64, file.ctime_nsec() as u32);
            return ended.saturating_sub(began.duration_since(UNIX_EPOCH).unwrap());
        }
        thread::sleep(Duration::from_millis(5));
    }
}

/// Whether everything is within the limits. What is not does not keep the rest from being measured.
fn measure(synced: &Path, lagune: &str, files: usize) -> bool {
    let folder = empty_folder("many-files");
    let server = folder.join("server");
    fs::create_dir(&server).unwrap();
    create_account(&server, "ada");
    let server = Process::start(&server);
    let (_, token) = client::login(&server.url(), "ada", PASSWORD, "another").unwrap();
    let another = Remote::new(&server.url(), &token);

    let lagune = || {
        let mut command = Command::new(lagune);
        command.env("XDG_STATE_HOME", &folder);
        command
    };
    let mut login = lagune();
    login.args(["login", &server.url(), "ada", "this"]);
    let mut login = login.stdin(Stdio::piped()).spawn().unwrap();
    writeln!(login.stdin.take().unwrap(), "{PASSWORD}").unwrap();
    assert!(login.wait().unwrap().success());
    let login = fs::read_to_string(folder.join("lagune/login")).unwrap();
    let number = login.lines().nth(1).unwrap();
    let status = folder.join(format!("lagune/{number}.status"));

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
        let start = Instant::now();
        let device = Running::start(lagune(), synced);
        let megabytes = device.memory() / 1_000_000;
        println!("first sync: {:.2?}, {megabytes} MB", start.elapsed());
    }

    if let Ok(profile) = env::var("PROFILE") {
        for round in 0..3 {
            for other in env::var("PROGRAMS").unwrap().split(' ') {
                let name = Path::new(other).file_name().unwrap().to_str().unwrap();
                let mut watcher = Command::new("sh");
                watcher
                    .args(["-c", &profile])
                    .env("OTHER", format!("{name}-{round}"));
                let mut watcher = watcher.spawn().unwrap();
                thread::sleep(Duration::from_secs(1));
                let start = Instant::now();
                let mut program = Command::new(other);
                program.env("XDG_STATE_HOME", &folder);
                let device = Running::start(program, synced);
                let took = start.elapsed();
                let megabytes = device.memory() / 1_000_000;
                println!("start of {name}: {took:.2?}, {megabytes} MB");
                drop(device);
                watcher.wait().unwrap();
            }
        }
    }
    let start = Instant::now();
    let mut device = Running::start(lagune(), synced);
    let took = start.elapsed();
    let mut is_fine = check_time("start, which reads every file", took, LONGEST_SCAN);
    is_fine &= check_memory(&device);
    let took = next_sync(&mut device, &status, SystemTime::now());
    is_fine &= check_time("scan with no changes", took, LONGEST_SCAN);
    // It rests now. If it took events meanwhile, the system would not drop any.
    device.signal(Signal::STOP);
    drop_events(synced);
    let since = SystemTime::now();
    device.signal(Signal::CONT);
    let took = next_sync(&mut device, &status, since);
    is_fine &= check_time("the same if events were dropped", took, LONGEST_SCAN);
    is_fine &= check_memory(&device);

    for number in 1..=10 {
        // At another moment each time, also before the device rests again.
        thread::sleep(Duration::from_millis(200 * number));
        let path = synced.join(path(files / 2 + number as usize));
        let start = Instant::now();
        fs::write(path, number.to_string()).unwrap();
        let entry = loop {
            let entries = another.sync(requests + number as i64, cursor, &Batch::new());
            if let Some(entry) = entries.unwrap().pop() {
                break entry;
            }
            device.check_runs();
            thread::sleep(Duration::from_millis(5));
        };
        let took = start.elapsed();
        assert!(matches!(entry, (_, Op::Edit { .. })), "{entry:?}");
        cursor = cursor.after(&entry);
        is_fine &= check_time("one changed file is on the server", took, LONGEST_WAY);
    }
    is_fine &= check_memory(&device);
    drop((device, server));
    fs::remove_dir_all(folder).unwrap();
    is_fine
}

fn check_time(what: &str, took: Duration, longest: Duration) -> bool {
    let is_fine = took < longest;
    let verdict = if is_fine { "" } else { ", too long" };
    println!("{what}: {took:.2?}{verdict}");
    is_fine
}

fn check_memory(device: &Running) -> bool {
    let most = device.memory();
    let is_fine = most < MOST_MEMORY;
    let verdict = if is_fine { "" } else { ", too much" };
    println!("most memory until now: {} MB{verdict}", most / 1_000_000);
    is_fine
}
