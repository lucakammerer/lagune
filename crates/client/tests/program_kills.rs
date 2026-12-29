//! The real program on two computers and the server in a process of its own, each killed again and again
//! while their users work, and often two or all of them at once. Nobody may lose anything by that.
//!
//! On Linux, strace kills them at one of their writes. macOS has no strace, so there a computer ends itself at one
//! of its steps, see `steps.rs`, and the server at any time.
//!
//! `KILL_SEED` chooses what one history is like, but not how fast everybody is. `KILL_SECONDS` says for how
//! long there are more of them.

#[allow(dead_code, reason = "this test kills in another way")]
#[path = "../../server/tests/common/strace.rs"]
mod strace;

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    env,
    fs::{self, File},
    io::{BufRead, BufReader, ErrorKind, Write},
    os::unix::process::ExitStatusExt,
    panic,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::atomic::{AtomicU64, AtomicUsize, Ordering},
    thread,
    time::{Duration, Instant, SystemTime},
};

use blake3::{Hash, Hasher, OutputReader};
use client::Remote;
use engine::{Kind, Op, Tree};
use protocol::{Batch, Cursor};
use rusqlite::Connection;
use rustix::{
    fs::{CWD, RenameFlags, renameat_with},
    io::Errno,
    process::{Signal, getpid, kill_process},
};
use server::Accounts;

const PASSWORD: &str = "Ä password";
/// Set in the process that is the server: its folder and its address.
const FOLDER: &str = "KILLED_SERVER";
const ADDRESS: &str = "KILLED_SERVER_ADDRESS";
/// After how many milliseconds it kills itself, if that is set too. Only on macOS.
const END: &str = "KILLED_SERVER_END";

const IS_MAC: bool = cfg!(target_os = "macos");

/// How many histories there are without either of them, and how many at the same time.
const HISTORIES: u64 = 40;
const THREADS: u64 = 4;

/// How often a program was killed at one of its writes, and how often the server and a computer were in the
/// same round.
static KILLS: AtomicUsize = AtomicUsize::new(0);
static TOGETHER: AtomicUsize = AtomicUsize::new(0);

const UNFINISHED: &str = ".cloud-unfinished";

/// Where the users save. A folder may not have come to a computer yet.
const PATHS: [&str; 8] = ["a", "b", "c", "d", "e", "f", "folder/a", "folder/b"];

struct Random(OutputReader);

impl Random {
    fn new(seed: u64) -> Self {
        Self(Hasher::new().update(&seed.to_le_bytes()).finalize_xof())
    }

    fn below(&mut self, end: usize) -> usize {
        let mut bytes = [0; 8];
        self.0.fill(&mut bytes);
        (u64::from_le_bytes(bytes) % end as u64) as usize
    }

    fn one_of<'a>(&mut self, all: &[&'a str]) -> &'a str {
        all[self.below(all.len())]
    }

    /// The argument for strace that kills a process at one of its first `calls`, or a bit later. On macOS it is
    /// for a computer itself, and `calls` do not count.
    fn kill(&mut self, calls: &[&str]) -> String {
        let call = self.one_of(calls);
        let most = 1 << self.below(8);
        let step = 1 + self.below(most);
        match IS_MAC {
            true => format!("kill {step}"),
            false => format!("inject={call}:signal=KILL:when={step}"),
        }
    }

    /// The same for the server. On macOS it says after how many milliseconds.
    fn kill_server(&mut self) -> String {
        match IS_MAC {
            true => self.below(800).to_string(),
            false => self.kill(&["write", "pwrite64", "fsync", "rename", "unlink", "writev"]),
        }
    }
}

/// Ends with `kill -9`, unless it is dead already. If it ended in any other way, that is an error.
struct Process(Child);

impl Process {
    fn is_dead(&mut self) -> bool {
        self.0.try_wait().unwrap().is_some()
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let status = self.0.wait().unwrap();
        if !thread::panicking() {
            assert_eq!(status.signal(), Some(9), "it was not killed: {status}");
        }
    }
}

/// So that a killed process is the child itself, and not strace.
fn traced(kill: Option<&str>) -> Command {
    let mut command = Command::new("strace");
    let calls = format!("trace={},?sendto,?clock_nanosleep", strace::WRITES);
    command.args(["-D", "-f", "-qq", "-o", "/dev/null", "-e", "signal=none"]);
    command.args(["-e", &calls]);
    if let Some(kill) = kill {
        command.args(["-e", kill]);
    }
    command
}

/// What it says goes there, so that it never waits for somebody who reads it.
fn log(path: &Path) -> File {
    File::options()
        .create(true)
        .append(true)
        .open(path)
        .unwrap()
}

/// `None` if it is killed before it listens.
fn start_server(folder: &Path, address: &str, kill: Option<&str>) -> Option<Process> {
    let program = env::current_exe().unwrap();
    let mut command = if IS_MAC {
        let mut command = Command::new(program);
        command.envs(kill.map(|kill| (END, kill)));
        command
    } else {
        let mut command = traced(kill);
        // It looks for garbage all the time, and not only every six hours.
        command.args(["-e", "inject=clock_nanosleep:retval=0:delay_exit=100000"]);
        command.arg(program);
        command
    };
    command.env(FOLDER, folder).env(ADDRESS, address);
    command.stderr(log(&folder.with_extension("said")));
    let mut child = command.stdout(Stdio::piped()).spawn().unwrap();
    let mut line = String::new();
    let stdout = child.stdout.take().unwrap();
    BufReader::new(stdout).read_line(&mut line).unwrap();
    let process = Process(child);
    line.starts_with("listening on ").then_some(process)
}

struct Computer {
    folder: PathBuf,
    program: Option<Process>,
    /// What its user has saved, and when, as long as nobody else can have it for sure.
    own: HashMap<Hash, SystemTime>,
}

impl Computer {
    fn new(folder: PathBuf, url: &str) -> Self {
        fs::create_dir_all(folder.join("synced")).unwrap();
        let computer = Self {
            folder,
            program: None,
            own: HashMap::new(),
        };
        let mut login = Command::new(env!("CARGO_BIN_EXE_lagune"))
            .env("XDG_STATE_HOME", computer.folder.join("state"))
            .args(["login", url, "ada", "a computer"])
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        writeln!(login.stdin.take().unwrap(), "{PASSWORD}").unwrap();
        assert!(login.wait().unwrap().success());
        computer
    }

    fn path(&self, path: &str) -> PathBuf {
        self.folder.join("synced").join(path)
    }

    /// Where its user works on a file.
    fn desk(&self) -> PathBuf {
        self.folder.join("desk")
    }

    fn start(&mut self, kill: Option<&str>) {
        // The one before has to be gone first.
        self.program = None;
        let mut command = match kill {
            Some(_) if !IS_MAC => traced(kill),
            _ => Command::new("env"),
        };
        if IS_MAC {
            command.envs(kill.map(|kill| ("LAGUNE_STEP", kill)));
        }
        command.args([env!("CARGO_BIN_EXE_lagune"), "sync"]);
        command.arg(self.path(""));
        command.env("XDG_STATE_HOME", self.folder.join("state"));
        command.stderr(log(&self.folder.join("said")));
        self.program = Some(Process(command.spawn().unwrap()));
    }

    /// When the last sync began, if `lagune status` says that nothing was left to do after it.
    fn is_synced_since(&self) -> Option<SystemTime> {
        let state = self.folder.join("state");
        let mut files = fs::read_dir(state.join("lagune")).unwrap();
        let file = files.find_map(|entry| {
            let path = entry.unwrap().path();
            path.extension()
                .is_some_and(|it| it == "status")
                .then_some(path)
        })?;
        // The program does not say it that exactly. Asked before, or it could be about a later sync.
        let since = fs::metadata(file).unwrap().modified().unwrap();
        let mut command = Command::new(env!("CARGO_BIN_EXE_lagune"));
        command.arg("status").env("XDG_STATE_HOME", state);
        let output = command.output().unwrap();
        assert!(output.status.success(), "{output:?}");
        let status = String::from_utf8(output.stdout).unwrap();
        let is_synced = status.lines().any(|line| line == "Everything is synced.");
        is_synced.then_some(since)
    }

    /// Every file with its content, while others change them.
    fn files(&self) -> BTreeMap<String, Hash> {
        let mut files = BTreeMap::new();
        let mut folders = vec![String::new()];
        while let Some(folder) = folders.pop() {
            let entries = match fs::read_dir(self.path(&folder)) {
                Err(error) if error.kind() == ErrorKind::NotFound => continue,
                entries => entries.unwrap(),
            };
            for entry in entries.map(Result::unwrap) {
                let path = format!("{folder}{}", entry.file_name().display());
                if path == UNFINISHED {
                    continue;
                }
                match fs::read(entry.path()) {
                    Ok(bytes) => {
                        files.insert(path, blake3::hash(&bytes));
                    }
                    Err(error) if error.kind() == ErrorKind::NotFound => {}
                    Err(error) if error.kind() == ErrorKind::IsADirectory => {
                        folders.push(format!("{path}/"));
                    }
                    Err(error) => panic!("{path}: {error}"),
                }
            }
        }
        files
    }
}

/// A file that a browser sends in parts.
struct Upload {
    id: u128,
    bytes: Vec<u8>,
    /// Where the next part begins.
    next: usize,
}

struct History {
    folder: PathBuf,
    random: Random,
    address: String,
    server: Option<Process>,
    computers: [Computer; 2],
    /// A device that only looks at what the server has.
    witness: Remote,
    cookie: String,
    upload: Option<Upload>,
    /// Every content that there ever was.
    saved: HashSet<Hash>,
    /// Those that no user has replaced or deleted.
    current: HashSet<Hash>,
    /// Those that the server has for sure, also as an old version.
    confirmed: HashSet<Hash>,
}

impl History {
    fn new(folder: &Path, seed: u64) -> Self {
        let _ = fs::remove_dir_all(folder);
        let server = folder.join("server");
        fs::create_dir_all(&server).unwrap();
        let accounts = Accounts::open(&server).unwrap();
        accounts.create("ada", PASSWORD).unwrap();
        drop(accounts);
        // Not one that the system gives to others while the server is gone.
        let address = format!("127.0.0.1:{}", 20_000 + seed % 10_000);
        let process = start_server(&server, &address, None);
        assert!(process.is_some(), "the server listens");
        let url = format!("http://{address}");
        let computers = ["first", "second"].map(|name| Computer::new(folder.join(name), &url));
        fs::create_dir(computers[0].path("folder")).unwrap();
        let (_, token) = client::login(&url, "ada", PASSWORD, "witness").unwrap();
        let witness = Remote::new(&url, &token);
        // So that the account has its journal.
        witness.sync(0, Cursor::START, &Batch::new()).unwrap();
        let login = format!(r#"{{"name":"ada","password":"{PASSWORD}","device":"browser"}}"#);
        let answer = ureq::post(format!("{url}/web/login"))
            .header("sec-fetch-site", "same-origin")
            .header("content-type", "application/json")
            .send(login)
            .unwrap();
        let cookie = answer.headers()["set-cookie"].to_str().unwrap();
        Self {
            folder: folder.into(),
            random: Random::new(seed),
            address,
            server: process,
            computers,
            witness,
            cookie: cookie.split(';').next().unwrap().into(),
            upload: None,
            saved: HashSet::new(),
            current: HashSet::new(),
            confirmed: HashSet::new(),
        }
    }

    /// Nobody ever saves the same twice.
    fn new_bytes(&mut self) -> Vec<u8> {
        let len = match self.random.below(3) {
            0 => 1_000_000 + self.random.below(3_000_000),
            _ => 100 + self.random.below(10_000),
        };
        let mut bytes = vec![0; len];
        self.random.0.fill(&mut bytes);
        self.saved.insert(blake3::hash(&bytes));
        bytes
    }

    /// The user gives a file its place at once, so everybody knows what was there until then.
    fn save(&mut self, who: usize, path: &str) {
        let bytes = self.new_bytes();
        let (desk, place) = (self.computers[who].desk(), self.computers[who].path(path));
        fs::write(&desk, &bytes).unwrap();
        loop {
            match renameat_with(CWD, &desk, CWD, &place, RenameFlags::EXCHANGE) {
                Err(Errno::NOENT) => {}
                result => {
                    result.unwrap();
                    self.throw_away(who);
                    break;
                }
            }
            match renameat_with(CWD, &desk, CWD, &place, RenameFlags::NOREPLACE) {
                Err(Errno::EXIST) => {}
                // There is no such folder yet.
                Err(Errno::NOENT) => return,
                result => {
                    result.unwrap();
                    break;
                }
            }
        }
        let hash = blake3::hash(&bytes);
        self.current.insert(hash);
        self.computers[who].own.insert(hash, SystemTime::now());
    }

    fn delete(&mut self, who: usize, path: &str) {
        let computer = &self.computers[who];
        match fs::rename(computer.path(path), computer.desk()) {
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            result => {
                result.unwrap();
                self.throw_away(who);
            }
        }
    }

    /// What was in the synced folder until now is on the desk.
    fn throw_away(&mut self, who: usize) {
        let computer = &mut self.computers[who];
        let hash = blake3::hash(&fs::read(computer.desk()).unwrap());
        fs::remove_file(computer.desk()).unwrap();
        assert!(self.saved.contains(&hash), "half a file");
        self.current.remove(&hash);
        if computer.own.remove(&hash).is_none() {
            // It can only have come from the server.
            self.confirmed.insert(hash);
        }
    }

    fn rename(&mut self, who: usize, old: &str, new: &str) {
        let [old, new] = [old, new].map(|path| self.computers[who].path(path));
        match renameat_with(CWD, &old, CWD, &new, RenameFlags::NOREPLACE) {
            Err(Errno::NOENT | Errno::EXIST) => {}
            result => result.unwrap(),
        }
    }

    /// The browser sends the next part. If it hears nothing, it tries that again later.
    fn send_part(&mut self) {
        let mut upload = self.upload.take().unwrap_or_else(|| Upload {
            bytes: self.new_bytes(),
            id: 1 + self.saved.len() as u128,
            next: 0,
        });
        let Upload { id, bytes, next } = &mut upload;
        let end = bytes.len().min(*next + 1_500_000);
        let place = format!(
            r#"{{"id":"{id:032x}","parent":"{:032x}","name":"upload {id}"}}"#,
            0
        );
        let size = bytes.len();
        let part = format!(r#"{{"upload":"{id:032x}","start":{next},"size":{size}}}"#);
        let answer = ureq::post(format!("http://{}/web/part", self.address))
            .header("sec-fetch-site", "same-origin")
            .header("cookie", &self.cookie)
            .header("lagune-account", "ada")
            .header("lagune-file", place)
            .header("lagune-part", part)
            .send(&bytes[*next..end])
            .and_then(|mut answer| answer.body_mut().read_to_string());
        match answer {
            Ok(answer) => {
                let digits = answer.trim_matches(|it: char| !it.is_ascii_digit());
                *next = digits.parse().unwrap();
            }
            Err(ureq::Error::StatusCode(status)) => panic!("the server refused a part: {status}"),
            Err(_) => {}
        }
        if *next == size {
            let hash = blake3::hash(bytes);
            self.current.insert(hash);
            self.confirmed.insert(hash);
        } else {
            self.upload = Some(upload);
        }
    }

    /// Whatever its user saved before a sync that left nothing to do is on the server.
    fn look_at_status(&mut self, who: usize) {
        if let Some(since) = self.computers[who].is_synced_since() {
            let own = &mut self.computers[who].own;
            let synced = own.extract_if(|_, saved| *saved < since);
            self.confirmed.extend(synced.map(|(hash, _)| hash));
        }
    }

    fn act(&mut self) {
        let who = self.random.below(2);
        let [path, other] = [(); 2].map(|()| self.random.one_of(&PATHS));
        match self.random.below(10) {
            0..5 => self.save(who, path),
            5 => self.delete(who, path),
            6 => self.rename(who, path, other),
            7 => self.look_at_status(who),
            _ => self.send_part(),
        }
    }

    fn start_server(&mut self, kill: Option<&str>) {
        self.server = None;
        let folder = self.folder.join("server");
        if self.random.below(3) == 0 {
            // As if a month had gone by. Not every time, because this also cleans up after the kill.
            let mut accounts = fs::read_dir(&folder).unwrap().map(|it| it.unwrap().path());
            let account = accounts.find(|path| path.is_dir()).unwrap();
            let journal = Connection::open(account.join("journal.sqlite")).unwrap();
            journal.execute("UPDATE garbage SET since = 0", ()).unwrap();
        }
        self.server = start_server(&folder, &self.address, kill);
    }

    /// Some of the three are killed while the users go on, each at one of its writes or in the end.
    fn round(&mut self) {
        let killed = 1 + self.random.below(7);
        let is_killed = |who: usize| (killed >> who) & 1 == 1;
        for who in 0..2 {
            let calls = [
                "write",
                "pwrite64",
                "fsync",
                "syncfs",
                "renameat2",
                "unlinkat",
                "sendto",
            ];
            let kill = is_killed(who).then(|| self.random.kill(&calls));
            if kill.is_some() || self.computers[who].program.is_none() {
                self.computers[who].start(kill.as_deref());
            }
        }
        let kill = is_killed(2).then(|| self.random.kill_server());
        if kill.is_some() || self.server.is_none() {
            self.start_server(kill.as_deref());
        }
        for _ in 0..4 + self.random.below(8) {
            self.act();
            let pause = self.random.below(150);
            thread::sleep(Duration::from_millis(pause as u64));
        }
        // Without a server, it was killed before it listened.
        let is_server_dead = self.server.as_mut().is_none_or(Process::is_dead);
        assert!(is_killed(2) || !is_server_dead, "the server just ended");
        if is_killed(2) {
            self.server = None;
        }
        let mut dead = 0;
        for (who, computer) in self.computers.iter_mut().enumerate() {
            let program = &mut computer.program;
            let is_dead = program.as_mut().is_none_or(Process::is_dead);
            assert!(is_killed(who) || !is_dead, "computer {who} just stopped");
            if is_killed(who) {
                *program = None;
                dead += usize::from(is_dead);
            }
        }
        KILLS.fetch_add(dead + usize::from(is_server_dead), Ordering::Relaxed);
        TOGETHER.fetch_add((is_server_dead && dead > 0).into(), Ordering::Relaxed);
        for computer in &self.computers {
            for (path, hash) in computer.files() {
                assert!(self.saved.contains(&hash), "{path:?} is half a file");
            }
        }
    }

    /// All that ever happened.
    fn journal(&self) -> Vec<Op> {
        let entries = self.witness.sync(0, Cursor::START, &Batch::new()).unwrap();
        entries.into_iter().map(|(_, op)| op).collect()
    }

    /// The same as [`Computer::files`], but on the server.
    fn files(&self) -> BTreeMap<String, Hash> {
        let mut tree = Tree::default();
        for op in self.journal() {
            tree.apply(&op).unwrap();
        }
        let files = tree.iter().filter_map(|(id, node)| match node.kind {
            Kind::File(content) => Some((tree.names(id).join("/"), content.0.into())),
            Kind::Folder => None,
        });
        files.collect()
    }

    /// Nobody is killed until everything is everywhere.
    fn settle(&mut self) {
        if self.server.is_none() {
            self.start_server(None);
        }
        let start = Instant::now();
        loop {
            for who in 0..2 {
                // It looks at once when it starts, and otherwise only every ten seconds.
                let now = SystemTime::now();
                self.computers[who].start(None);
                let computer = &self.computers[who];
                while computer.is_synced_since().is_none_or(|since| since < now) {
                    assert!(start.elapsed() < Duration::from_secs(120), "never synced");
                    thread::sleep(Duration::from_millis(20));
                }
                self.look_at_status(who);
            }
            let [first, second] = self.computers.each_ref().map(Computer::files);
            let files = self.files();
            if first == files && second == files {
                return;
            }
            assert!(
                start.elapsed() < Duration::from_secs(120),
                "{files:#?} on the server, and {first:#?} and {second:#?}"
            );
        }
    }

    fn check(&mut self) {
        self.settle();
        let files = self.files();
        let there: HashSet<_> = files.values().copied().collect();
        let lost: Vec<_> = self.current.difference(&there).collect();
        assert!(lost.is_empty(), "lost {lost:?} of {files:#?}");

        let ops = self.journal();
        let mut versions = HashSet::new();
        for content in ops.iter().filter_map(Op::content) {
            let chunks = self.witness.chunks(content).unwrap();
            let chunks = chunks.expect("no version is ever gone");
            let chunks = chunks.iter().map(|it| self.witness.get(it).unwrap());
            let hash = blake3::hash(&chunks.collect::<Vec<_>>().concat());
            assert_eq!(hash, content.0);
            versions.insert(hash);
        }
        let lost: Vec<_> = self.confirmed.difference(&versions).collect();
        assert!(lost.is_empty(), "lost {lost:?}, which was confirmed");

        for computer in &self.computers {
            let start = Instant::now();
            loop {
                let unfinished = fs::read_dir(computer.path(UNFINISHED)).unwrap();
                let mut left: Vec<_> = unfinished.map(|entry| entry.unwrap().path()).collect();
                // An empty folder.
                left.retain(|path| !path.ends_with("complete") || fs::remove_dir(path).is_err());
                if left.is_empty() {
                    break;
                }
                // On macOS the program, which still runs, creates such a file for a moment now and then.
                let is_marker = |path: &PathBuf| {
                    let name = path.file_name().unwrap();
                    IS_MAC && name.to_string_lossy().starts_with("flush-")
                };
                let is_soon = start.elapsed() < Duration::from_secs(10);
                assert!(is_soon && left.iter().all(is_marker), "{left:?}");
                thread::sleep(Duration::from_millis(5));
            }
        }
    }
}

fn run(folder: &Path, seed: u64) {
    let mut history = History::new(folder, seed);
    for _ in 0..2 {
        for _ in 0..4 {
            history.round();
        }
        history.check();
    }
}

fn main() {
    if let Some(folder) = env::var_os(FOLDER) {
        if let Ok(end) = env::var(END) {
            let end = Duration::from_millis(end.parse().unwrap());
            thread::spawn(move || {
                thread::sleep(end);
                kill_process(getpid(), Signal::KILL)
            });
        }
        let accounts = Accounts::open(folder.as_ref()).unwrap();
        return server::serve(accounts, &env::var(ADDRESS).unwrap(), None).unwrap();
    }
    let get = |name| {
        env::var(name)
            .ok()
            .map(|value| value.parse::<u64>().unwrap())
    };
    let (seed, seconds) = (get("KILL_SEED"), get("KILL_SECONDS"));
    let first = seed.unwrap_or(1);
    let start = Instant::now();
    let count = seed.map_or(HISTORIES, |_| 1);
    let is_over = |seed: u64| match seconds {
        Some(seconds) => start.elapsed() >= Duration::from_secs(seconds),
        None => seed >= first + count,
    };
    let next = AtomicU64::new(first);
    thread::scope(|scope| {
        for thread in 0..THREADS {
            let (next, is_over) = (&next, &is_over);
            scope.spawn(move || {
                let folder = format!("program-kills-{thread}");
                let folder = Path::new(env!("CARGO_TARGET_TMPDIR")).join(folder);
                loop {
                    let seed = next.fetch_add(1, Ordering::Relaxed);
                    if is_over(seed) {
                        return;
                    }
                    if panic::catch_unwind(|| run(&folder, seed)).is_err() {
                        for name in ["server.said", "first/said", "second/said"] {
                            let said = fs::read_to_string(folder.join(name));
                            println!("{name}: {}", said.unwrap_or_default());
                        }
                        let test = "cargo test -p client --test program_kills";
                        panic!("again: KILL_SEED={seed} {test}");
                    }
                }
            });
        }
    });
    let count = next.into_inner() - first - THREADS;
    let [kills, together] = [&KILLS, &TOGETHER].map(|count| count.load(Ordering::Relaxed) as u64);
    println!("{count} histories, {kills} kills at a write, {together} times server and computer");
    // One alone may be a quiet one.
    let is_one = seed.is_some() && seconds.is_none();
    assert!(is_one || kills >= 3 * count && together > 0);
}
