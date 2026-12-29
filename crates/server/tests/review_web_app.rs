//! What two reviews of the web app have tried. About half of it was possible then.

mod common;
#[path = "common/cursor.rs"]
mod cursor;

use std::{
    env, fs,
    io::{BufRead, BufReader, Read, Write},
    net::TcpStream,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

use blake3::Hash;
use client::Remote;
use common::{PASSWORD, Process, create_account, empty_folder};
use cursor::cursor_after;
use engine::{Content, FileId, Kind, Op, Tree};
use protocol::{Batch, Cursor};
use rusqlite::Connection;
use serde_json::{Value, json};
use server::Accounts;

const LONG_PASSWORD: &str = "sixteen letters.";

/// Closes the connection after the answer. The status, and everything after the head.
fn raw(address: &str, head: &str, body: &[u8]) -> (u16, String, Vec<u8>) {
    let mut stream = TcpStream::connect(address).unwrap();
    let patience = Some(Duration::from_secs(120));
    stream.set_read_timeout(patience).unwrap();
    let head = format!(
        "{head}\r\nhost: cloud\r\nconnection: close\r\ncontent-length: {}\r\n\r\n",
        body.len()
    );
    stream.write_all(head.as_bytes()).unwrap();
    let _ = stream.write_all(body);
    let mut answer = Vec::new();
    let _ = stream.read_to_end(&mut answer);
    let end = answer.windows(4).position(|it| it == b"\r\n\r\n");
    let Some(end) = end else {
        return (0, String::new(), answer);
    };
    let head = String::from_utf8_lossy(&answer[..end]).into_owned();
    let status = head[9..12].parse().unwrap();
    (status, head, answer[end + 4..].to_vec())
}

struct Browser {
    address: String,
    cookie: String,
    account: String,
}

fn login_body(name: &str, password: &str) -> Vec<u8> {
    let login = json!({ "name": name, "password": password, "device": "browser" });
    login.to_string().into()
}

fn sign_in(address: &str, name: &str, password: &str, more: &str) -> (u16, String) {
    let head = format!(
        "POST /web/login HTTP/1.1\r\nsec-fetch-site: same-origin\r\n\
         content-type: application/json{more}"
    );
    let (status, head, _) = raw(address, &head, &login_body(name, password));
    let cookie = head.lines().find_map(|line| {
        let (_, cookie) = line.split_once("set-cookie: ")?;
        cookie.split(';').next()
    });
    (status, cookie.unwrap_or_default().into())
}

impl Browser {
    fn new(process: &Process, name: &str) -> Self {
        let (status, cookie) = sign_in(&process.address, name, PASSWORD, "");
        assert_eq!(status, 200);
        let address = process.address.clone();
        let account = name.into();
        Self {
            address,
            cookie,
            account,
        }
    }

    fn head(&self, ask: &str) -> String {
        format!(
            "{ask} HTTP/1.1\r\nsec-fetch-site: same-origin\r\ncookie: {}\r\nlagune-account: {}",
            self.cookie, self.account
        )
    }

    fn get(&self, path: &str) -> (u16, Vec<u8>) {
        let (status, _, body) = raw(&self.address, &self.head(&format!("GET /web/{path}")), b"");
        (status, body)
    }

    fn json(&self, path: &str) -> Value {
        let (status, body) = self.get(path);
        assert_eq!(status, 200, "{path}");
        serde_json::from_slice(&body).unwrap()
    }

    fn seen(&self) -> Value {
        self.json(&format!("folder/{:032x}", 0))["seen"].clone()
    }

    fn post(&self, path: &str, body: &Value) -> u16 {
        let head = self.head(&format!("POST /web/{path}"));
        let head = format!("{head}\r\ncontent-type: application/json");
        raw(&self.address, &head, body.to_string().as_bytes()).0
    }

    fn upload(&self, id: u128, name: &str, bytes: &[u8]) -> u16 {
        let head = self.head("POST /web/upload");
        let head = format!("{head}\r\nlagune-file: {}", at(id, 0, name));
        raw(&self.address, &head, bytes).0
    }
}

fn at(id: u128, parent: u128, name: &str) -> Value {
    json!({ "id": format!("{id:032x}"), "parent": format!("{parent:032x}"), "name": name })
}

fn after(seen: &Value, id: u128) -> Value {
    json!({ "id": format!("{id:032x}"), "seen": seen })
}

struct Laptop {
    remote: Remote,
    number: i64,
    cursor: Cursor,
    tree: Tree,
}

impl Laptop {
    fn new(process: &Process, name: &str) -> Self {
        let (_, token) = client::login(&process.url(), name, PASSWORD, "laptop").unwrap();
        Self {
            remote: Remote::new(&process.url(), &token),
            number: 0,
            cursor: Cursor::START,
            tree: Tree::default(),
        }
    }

    fn sync(&mut self, batch: &Batch) -> usize {
        self.number += 1;
        let entries = self.remote.sync(self.number, self.cursor, batch).unwrap();
        self.cursor = cursor_after(self.cursor, &entries);
        for (_, op) in &entries {
            self.tree.apply(op).unwrap();
        }
        entries.len()
    }

    fn change(&mut self, batch: &Batch) {
        self.sync(&Batch::new());
        assert_eq!(self.sync(batch), batch.len());
    }

    /// What is at the place now.
    fn content(&mut self, name: &str) -> Option<Content> {
        self.sync(&Batch::new());
        let id = self.tree.at(FileId::ROOT, name)?;
        match self.tree.get(id)?.kind {
            Kind::File(content) => Some(content),
            Kind::Folder => None,
        }
    }
}

fn content(bytes: &[u8]) -> Content {
    Content(blake3::hash(bytes).into())
}

fn folder(id: u128, parent: u128, name: &str) -> (Op, Vec<Hash>) {
    let op = Op::Create {
        id: FileId(id),
        parent: FileId(parent),
        name: name.into(),
        kind: Kind::Folder,
    };
    (op, Vec::new())
}

fn file(id: u128, parent: u128, name: &str, bytes: &[u8]) -> (Op, Vec<Hash>) {
    let op = Op::Create {
        id: FileId(id),
        parent: FileId(parent),
        name: name.into(),
        kind: Kind::File(content(bytes)),
    };
    (op, vec![blake3::hash(bytes)])
}

fn delete(id: u128) -> (Op, Vec<Hash>) {
    (Op::Delete { id: FileId(id) }, Vec::new())
}

fn random_bytes(number: u64, len: usize) -> Vec<u8> {
    let mut bytes = vec![0; len];
    let mut hasher = blake3::Hasher::new();
    hasher.update(&number.to_le_bytes());
    hasher.finalize_xof().fill(&mut bytes);
    bytes
}

/// Nothing is ever overwritten or deleted that was not on the screen.
#[test]
fn a_restore_replaces_nothing_that_nobody_has_seen() {
    let place = empty_folder("review-restore");
    create_account(&place, "ada");
    let process = Process::start(&place);
    let browser = Browser::new(&process, "ada");
    let mut laptop = Laptop::new(&process, "ada");
    for bytes in [&b"old"[..], b"new", b"newest"] {
        laptop.remote.put(bytes).unwrap();
    }
    laptop.change(&vec![
        file(1, 0, "deleted", b"old"),
        file(2, 0, "edited", b"old"),
    ]);
    laptop.change(&vec![delete(1)]);
    let edit = |bytes: &[u8]| {
        let id = FileId(2);
        let op = Op::Edit {
            id,
            content: content(bytes),
        };
        (op, vec![blake3::hash(bytes)])
    };
    laptop.change(&vec![edit(b"new")]);
    // The user looks at the trash and at the versions.
    let trash = browser.json("deleted");
    let first = trash["files"][0]["version"].clone();
    let versions = browser.json(&format!("versions/{:032x}", 2));
    let second = versions["versions"][1]["version"].clone();
    // Meanwhile somebody writes another file there, and edits the other one again.
    laptop.change(&vec![file(3, 0, "deleted", b"newest")]);
    laptop.change(&vec![edit(b"newest")]);
    let restore = |path: &str, version: &Value, list: &Value| {
        let seen = &list["seen"];
        browser.post(
            "restore",
            &json!({ "path": path, "version": version, "seen": seen }),
        )
    };
    let answers = [
        restore("deleted", &first, &trash),
        restore("edited", &second, &versions),
    ];
    assert_eq!(answers, [409, 409]);
    let now = ["deleted", "edited"].map(|name| laptop.content(name));
    // What was replaced must at least be a version still.
    for id in [3, 2] {
        let versions = browser.json(&format!("versions/{id:032x}"));
        let sizes = versions["versions"].as_array().unwrap().iter();
        assert!(sizes.map(|it| &it["size"]).any(|size| *size == 6), "LOST");
    }
    assert_eq!(
        now,
        [Some(content(b"newest")); 2],
        "replaced without a word"
    );
    // After another look it is what the user wants.
    let versions = browser.json(&format!("versions/{:032x}", 2));
    assert_eq!(restore("edited", &second, &versions), 200);
    assert_eq!(laptop.content("edited"), Some(content(b"old")));
}

/// Things about deletions that the tests of the branch leave out.
#[test]
fn a_deletion_takes_only_what_is_there_and_was_seen() {
    let place = empty_folder("review-delete");
    create_account(&place, "ada");
    let process = Process::start(&place);
    let browser = Browser::new(&process, "ada");
    let mut laptop = Laptop::new(&process, "ada");
    laptop.remote.put(b"old").unwrap();
    laptop.remote.put(b"new").unwrap();
    laptop.change(&vec![
        folder(1, 0, "folder"),
        file(2, 1, "moved out", b"old"),
        file(3, 0, "twice", b"old"),
        file(4, 0, "by the laptop", b"old"),
    ]);
    let seen = &browser.seen();
    // Moved out after the look: it is not in the folder any more, so it stays.
    let op = Op::Move {
        id: FileId(2),
        parent: FileId::ROOT,
        name: "moved out".into(),
    };
    laptop.change(&vec![(op, Vec::new())]);
    assert_eq!(browser.post("delete", &after(seen, 1)), 200);
    assert_eq!(laptop.content("moved out"), Some(content(b"old")));
    // The answer is lost, a conflict of a device brings the file back with its id, and the browser
    // sends the same again.
    assert_eq!(browser.post("delete", &after(seen, 3)), 200);
    laptop.change(&vec![file(3, 0, "twice", b"new")]);
    assert_eq!(browser.post("delete", &after(seen, 3)), 409);
    assert_eq!(laptop.content("twice"), Some(content(b"new")));
    // What another device has deleted is not there any more.
    laptop.change(&vec![delete(4)]);
    assert_eq!(browser.post("delete", &after(seen, 4)), 404);
    // Into a folder that is gone.
    let into = at(9, 1, "lost?").to_string();
    let head = format!(
        "{}\r\nlagune-file: {into}",
        browser.head("POST /web/upload")
    );
    assert_eq!(raw(&browser.address, &head, b"bytes").0, 404);
}

/// `start` with a folder that has no accounts yet.
fn first(folder: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_lagune-server"));
    command.arg("start").args([folder, "127.0.0.1:0".as_ref()]);
    command.env("LAGUNE_ACCOUNT", "demo");
    command.env("LAGUNE_PASSWORD", LONG_PASSWORD);
    command
}

/// The page of somebody else only needs `<img src="https://folder.example/login">`, ten times.
#[test]
fn a_foreign_page_does_not_lock_out_its_visitor() {
    let folder = empty_folder("review-lockout");
    let process = Process::spawn(first(&folder));
    let from = "\r\nx-forwarded-for: 203.0.113.7";
    for (ask, status) in [
        ("GET /login", 405),
        ("GET /web/login", 403),
        ("POST /login", 403),
        ("POST /web/login", 403),
    ] {
        let page = "origin: https://evil.example\r\nsec-fetch-site: cross-site";
        let head = format!("{ask} HTTP/1.1\r\n{page}{from}");
        for _ in 0..10 {
            let head = head.replace(
                "GET /login HTTP/1.1\r\norigin: https://evil.example",
                "GET /login HTTP/1.1",
            );
            assert_eq!(raw(&process.address, &head, b"").0, status, "{ask}");
        }
    }
    let (status, _) = sign_in(&process.address, "demo", LONG_PASSWORD, from);
    assert_eq!(status, 200, "the visitor of a foreign page cannot sign in");
}

/// Of the two addresses `/login` has its test in `start.rs`.
#[test]
fn the_sign_in_of_the_app_is_limited_too() {
    let folder = empty_folder("review-limit");
    let process = Process::spawn(first(&folder));
    let from = |last: &str| format!("\r\nx-forwarded-for: 198.51.100.1, {last}");
    for _ in 0..10 {
        let answer = sign_in(&process.address, "demo", "wrong", &from("203.0.113.7"));
        assert_eq!(answer.0, 401);
    }
    let answer = |last| sign_in(&process.address, "demo", LONG_PASSWORD, &from(last)).0;
    assert_eq!(answer("203.0.113.7"), 429);
    assert_eq!(answer("203.0.113.8"), 200);
}

/// "If the folder is empty, it makes the account first." This one is not.
#[test]
fn the_first_start_removes_nothing_that_it_has_not_made() {
    let folder = empty_folder("review-new");
    create_account(&folder, "ada");
    fs::create_dir(folder.join("new")).unwrap();
    fs::write(folder.join("new/thesis.txt"), "three years").unwrap();
    let mut child = first(&folder).stdout(Stdio::piped()).spawn().unwrap();
    let mut line = String::new();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    stdout.read_line(&mut line).unwrap();
    child.kill().unwrap();
    child.wait().unwrap();
    let accounts = Accounts::open(&folder).unwrap();
    accounts.login("ada", PASSWORD, "x").unwrap();
    assert_eq!(line, "", "it started");
    assert!(folder.join("new/thesis.txt").exists(), "removed");
    // Nor does it leave anything there.
    assert!(!folder.join("lagune").exists());
    assert!(!folder.join(".lagune-lock").exists());
}

/// The account and a folder for its files, or an explanation.
fn is_complete(folder: &Path) -> Result<(), String> {
    let look = || {
        let accounts = Accounts::open(&folder.join("lagune"))?;
        let token = accounts.login("demo", LONG_PASSWORD, "test")?;
        accounts.enter(&token)?.1.deleted()
    };
    match look() {
        Ok(deleted) if deleted.is_empty() => Ok(()),
        other => Err(format!("{:?}", other.map(|it| it.len()))),
    }
}

fn start(mut command: Command) -> Child {
    command.stdout(Stdio::null()).stderr(Stdio::null());
    command.spawn().unwrap()
}

fn first_start() -> Duration {
    let folder = empty_folder("review-first");
    let start = Instant::now();
    drop(Process::spawn(first(&folder)));
    is_complete(&folder).unwrap();
    start.elapsed()
}

#[test]
fn a_first_start_that_is_killed_leaves_nothing_half() {
    let whole = first_start();
    let mut outcomes = [0, 0];
    for moment in 0..30 {
        let folder = empty_folder("review-killed-start");
        let mut child = start(first(&folder));
        thread::sleep(whole * moment / 25);
        child.kill().unwrap();
        child.wait().unwrap();
        outcomes[usize::from(folder.join("lagune").exists())] += 1;
        drop(Process::spawn(first(&folder)));
        is_complete(&folder).unwrap();
        assert!(!folder.join(".lagune-unfinished").exists());
    }
    println!("{whole:?} for a first start, killed before and after the end: {outcomes:?}");
}

/// For example an old and a new container during an update, both with the same new volume.
#[test]
fn two_first_starts_at_once_leave_nothing_half() {
    let whole = first_start();
    let mut wrong = Vec::new();
    for moment in 0..30 {
        let folder = empty_folder("review-two-starts");
        let mut one = start(first(&folder));
        thread::sleep(whole * moment / 30);
        let mut other = start(first(&folder));
        thread::sleep(whole * 2);
        for child in [&mut one, &mut other] {
            child.kill().unwrap();
            child.wait().unwrap();
        }
        // As Docker does after an error. Fails if the server does not start.
        drop(Process::spawn(first(&folder)));
        if let Err(why) = is_complete(&folder) {
            wrong.push(format!("{moment}: {why}"));
        }
    }
    assert!(wrong.is_empty(), "{} of 30: {wrong:#?}", wrong.len());
}

/// In megabytes: now, and at most.
fn memory(process: &Process) -> [u64; 2] {
    let status = fs::read_to_string(format!("/proc/{}/status", process.child.id())).unwrap();
    ["VmRSS:", "VmHWM:"].map(|name| {
        let line = status
            .lines()
            .find_map(|line| line.strip_prefix(name))
            .unwrap();
        let kilobytes: u64 = line.trim().trim_end_matches(" kB").parse().unwrap();
        kilobytes / 1024
    })
}

/// `mem_limit` in compose.yaml. Whoever needs more is killed, and with it the server for everybody.
const LIMIT: u64 = 512;

/// Of 32 MB, so that it is in no buffer of the system.
fn put_large_file(process: &Process, name: &str) {
    let mut laptop = Laptop::new(process, name);
    let chunk = vec![7; 4 * 1024 * 1024];
    let hash = laptop.remote.put(&chunk).unwrap();
    let (op, _) = file(1, 0, "large", &chunk.repeat(8));
    laptop.change(&vec![(op, vec![hash; 8])]);
}

/// Nobody reads any of it.
fn start_download(browser: &Browser) -> TcpStream {
    let mut stream = TcpStream::connect(&browser.address).unwrap();
    let head = browser.head(&format!("GET /web/file/{:032x}", 1));
    write!(stream, "{head}\r\nhost: cloud\r\n\r\n").unwrap();
    stream
}

/// Otherwise an account that has broken off a few of them could never look at a file again.
#[test]
fn a_download_that_breaks_off_makes_room_for_another() {
    let place = empty_folder("review-broken-downloads");
    let process = {
        create_account(&place, "ada");
        create_account(&place, "bob");
        Process::start(&place)
    };
    let [ada, bob] = ["ada", "bob"].map(|name| {
        put_large_file(&process, name);
        Browser::new(&process, name)
    });
    let whole = |browser: &Browser| {
        let (status, body) = browser.get(&format!("file/{:032x}", 1));
        // It has the lengths of the pieces too.
        (status, body.len() > 32 * 1024 * 1024)
    };
    let mut open: Vec<_> = (0..16).map(|_| start_download(&ada)).collect();
    for stream in &mut open {
        let mut start = [0; 12];
        stream.read_exact(&mut start).unwrap();
        assert_eq!(&start, b"HTTP/1.1 200");
    }
    let start = Instant::now();
    assert_eq!(whole(&bob), (200, true));
    assert!(start.elapsed() < Duration::from_secs(10), "bob had to wait");
    let (status, body) = ada.get(&format!("file/{:032x}", 1));
    assert_eq!((status, &*body), (503, br#"{"error":"busy"}"#.as_slice()));
    drop(open);
    assert_eq!(whole(&ada), (200, true));
}

#[test]
fn one_browser_cannot_take_all_memory_with_downloads() {
    let place = empty_folder("review-downloads");
    create_account(&place, "ada");
    let process = Process::start(&place);
    let browser = Browser::new(&process, "ada");
    put_large_file(&process, "ada");
    println!("before: {:?} MB", memory(&process));
    let mut open = Vec::new();
    for count in 1..=200 {
        open.push(start_download(&browser));
        if [25, 50, 100, 200].contains(&count) {
            thread::sleep(Duration::from_secs(4));
            println!(
                "{count} downloads that nobody reads: {:?} MB",
                memory(&process)
            );
        }
    }
    let [_, most] = memory(&process);
    assert!(most < LIMIT, "{most} MB");
}

#[test]
fn one_search_cannot_take_all_memory() {
    let place = empty_folder("review-nested");
    create_account(&place, "ada");
    let process = Process::start(&place);
    let browser = Browser::new(&process, "ada");
    let mut laptop = Laptop::new(&process, "ada");
    // The deepest have the lowest ids, so they are the first ones that are found.
    let depth = 20_000;
    let name = "a".repeat(255);
    let id = |level: u128| if level == 0 { 0 } else { 1_000_000 - level };
    let batch = (1..=depth).map(|level| folder(id(level), id(level - 1), &name));
    laptop.change(&batch.collect());
    println!("before: {:?} MB", memory(&process));
    let start = Instant::now();
    let (status, body) = browser.get("search?q=a");
    println!(
        "{depth} folders in each other: {status}, {} MB in {:?}, memory {:?} MB",
        body.len() / 1_000_000,
        start.elapsed(),
        memory(&process)
    );
    let [_, most] = memory(&process);
    assert!(most < LIMIT, "{most} MB");
    let found: Value = {
        let start = body.iter().position(|&byte| byte == b'{').unwrap();
        let end = body.iter().rposition(|&byte| byte == b'}').unwrap();
        serde_json::from_slice(&body[start..=end]).unwrap()
    };
    assert_eq!(found["found"][0]["cut"], true);

    // The same names once more, in the list of what is gone.
    laptop.remote.put(b"bytes").unwrap();
    let files = (1..=2_000).map(|level| file(id(level) + 2_000_000, id(level), "file", b"bytes"));
    laptop.change(&files.collect());
    let whole = json!({ "id": format!("{:032x}", id(1)), "seen": browser.seen() });
    assert_eq!(browser.post("delete", &whole), 200);
    let (status, _) = browser.get("deleted");
    println!("deleted: {status}, memory {:?} MB", memory(&process));
    assert_eq!(status, 200);
    let [_, most] = memory(&process);
    assert!(most < LIMIT, "{most} MB");
}

/// Each needs memory until its last byte is read, and that can be never.
#[test]
fn lists_that_nobody_reads_do_not_take_all_memory() {
    let place = empty_folder("review-lists");
    create_account(&place, "ada");
    let process = quiet(&place);
    let browser = Browser::new(&process, "ada");
    let mut laptop = Laptop::new(&process, "ada");
    laptop.remote.put(b"bytes").unwrap();
    // So deep that the paths alone are 160 MB.
    let (large, small, name) = (15, 100, "n".repeat(200));
    let above = (1..=large).map(|id| folder(id, id - 1, &"d".repeat(250)));
    laptop.change(&above.chain([folder(small, 0, "small")]).collect());
    for part in 1..=8 {
        let ids = part * 5_000..(part + 1) * 5_000;
        let files = ids.map(|id| file(id, large, &format!("{id}{name}"), b"bytes"));
        laptop.change(&files.collect());
    }
    println!("before: {:?} MB", memory(&process));
    let mut open_many = |path: &str| {
        let head = browser.head(&format!("GET /web/{path}"));
        let ask = |_| {
            let mut stream = TcpStream::connect(&process.address).unwrap();
            write!(stream, "{head}\r\nhost: cloud\r\n\r\n").unwrap();
            stream
        };
        let open: Vec<_> = (0..40).map(ask).collect();
        thread::sleep(Duration::from_secs(8));
        println!("40 times {path}: {:?} MB", memory(&process));
        let start = Instant::now();
        assert_eq!(browser.get(&format!("folder/{small:032x}")).0, 200);
        laptop.sync(&Batch::new());
        let waited = start.elapsed();
        assert!(waited < Duration::from_secs(8), "{path}: {waited:?}");
        drop(open);
        browser.json(path)
    };
    let list = open_many(&format!("folder/{large:032x}"));
    assert_eq!(list["entries"].as_array().unwrap().len(), 40_000);
    assert_eq!(browser.post("delete", &after(&browser.seen(), 1)), 200);
    let list = open_many("deleted");
    let shown = list["files"].as_array().unwrap().len();
    assert!(shown > 5_000);
    assert_eq!(list["left_out"], 40_000 - shown);
    let [_, most] = memory(&process);
    assert!(most < LIMIT, "{most} MB");
}

/// `UPLOADS_OF_ONE`: "So that one account cannot keep all".
#[test]
fn slow_uploads_of_one_account_do_not_stop_those_of_another() {
    let place = empty_folder("review-slow");
    create_account(&place, "ada");
    create_account(&place, "bob");
    let process = Process::start(&place);
    let ada = Browser::new(&process, "ada");
    let bob = Browser::new(&process, "bob");
    let slow: Vec<_> = (0..80)
        .map(|number| {
            let mut stream = TcpStream::connect(&process.address).unwrap();
            let head = ada.head("POST /web/upload");
            let place = at(100 + number, 0, &number.to_string());
            let end = "host: cloud\r\ncontent-length: 5\r\n\r\nhalf";
            write!(stream, "{head}\r\nlagune-file: {place}\r\n{end}").unwrap();
            stream
        })
        .collect();
    thread::sleep(Duration::from_secs(1));
    let start = Instant::now();
    assert_eq!(bob.upload(1, "file", b"bytes"), 200);
    assert!(
        start.elapsed() < Duration::from_secs(10),
        "{:?}",
        start.elapsed()
    );
    drop(slow);
}

/// How much of a disk has to stay free is not decided yet, see DECISIONS.md.
#[test]
#[ignore = "needs a small disk of its own, whose folder is in REVIEW_FULL_DISK"]
fn what_is_possible_with_a_full_disk() {
    let disk = PathBuf::from(env::var_os("REVIEW_FULL_DISK").unwrap());
    create_account(&disk, "ada");
    let process = Process::start(&disk);
    let browser = Browser::new(&process, "ada");
    assert_eq!(browser.upload(1, "small", b"small"), 200);
    let free = |when: &str| {
        let output = Command::new("df").arg("-k").arg(&disk).output().unwrap();
        let text = String::from_utf8(output.stdout).unwrap();
        println!("{when}: {}", text.lines().last().unwrap());
    };
    free("before");
    let large = random_bytes(1, 60_000_000);
    println!("60 MB: {}", browser.upload(2, "large", &large));
    free("after the large one, which is not there");
    let mut number = 100;
    for len in [300_000, 20_000, 1_000, 10] {
        let mut taken = 0;
        while browser.upload(
            number,
            &number.to_string(),
            &random_bytes(number as u64, len),
        ) == 200
        {
            number += 1;
            taken += 1;
            assert!(taken < 5000);
        }
        println!("{taken} more files with {len} bytes");
    }
    free("full");
    let ask = |browser: &Browser, address: &str| {
        let browser = Browser {
            address: address.into(),
            cookie: browser.cookie.clone(),
            account: browser.account.clone(),
        };
        let read = browser.get(&format!("file/{:032x}", 1));
        println!("read: {} {:?}", read.0, String::from_utf8_lossy(&read.1));
        let seen = browser.seen();
        println!("delete: {}", browser.post("delete", &after(&seen, 100)));
        println!("sign in: {}", sign_in(address, "ada", PASSWORD, "").0);
        println!("health: {}", raw(address, "GET /health HTTP/1.1", b"").0);
        read
    };
    let whole = |read: (u16, Vec<u8>)| read.0 == 200 && read.1.windows(5).any(|it| it == b"small");
    assert!(whole(ask(&browser, &process.address)));
    drop(process);

    // A restart, for example because somebody hopes that this helps.
    let mut command = Command::new(env!("CARGO_BIN_EXE_lagune-server"));
    command.arg("serve").args([&*disk, "127.0.0.1:0".as_ref()]);
    command.env(common::KEEP_FREE, "0");
    let mut child = command.stdout(Stdio::piped()).spawn().unwrap();
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    println!("after a restart the server says {line:?}");
    let address = line.trim_end().strip_prefix("listening on ");
    let read = address.map(|address| ask(&browser, address));
    let _ = child.kill();
    child.wait().unwrap();
    assert!(
        read.is_some_and(whole),
        "it does not start, or the file cannot be read"
    );
}

fn rename(id: u128, name: &str) -> (Op, Vec<Hash>) {
    let op = Op::Move {
        id: FileId(id),
        parent: FileId::ROOT,
        name: name.into(),
    };
    (op, Vec::new())
}

/// The content of a file, wherever it is.
fn content_of(laptop: &mut Laptop, id: u128) -> Option<Content> {
    laptop.sync(&Batch::new());
    match laptop.tree.get(FileId(id))?.kind {
        Kind::File(content) => Some(content),
        Kind::Folder => None,
    }
}

/// Another folder has the name now, so another file has the path. Only the folder has a new entry in the
/// journal, not the file in it.
#[test]
fn a_restore_notices_that_another_folder_is_there() {
    let place = empty_folder("again-folders");
    create_account(&place, "ada");
    let process = Process::start(&place);
    let browser = Browser::new(&process, "ada");
    let mut laptop = Laptop::new(&process, "ada");
    for bytes in [&b"old"[..], b"new", b"another"] {
        laptop.remote.put(bytes).unwrap();
    }
    let edit = |id: u128| {
        let op = Op::Edit {
            id: FileId(id),
            content: content(b"new"),
        };
        (op, vec![blake3::hash(b"new")])
    };
    laptop.change(&vec![
        folder(1, 0, "swapped"),
        file(2, 1, "x", b"old"),
        folder(3, 0, "other"),
        file(4, 3, "x", b"another"),
        folder(5, 0, "deleted"),
        file(6, 5, "x", b"old"),
        folder(7, 0, "third"),
        file(8, 7, "x", b"another"),
    ]);
    laptop.change(&vec![edit(2), delete(6), delete(5)]);
    let versions = browser.json(&format!("versions/{:032x}", 2));
    let trash = browser.json("deleted");
    assert_eq!(trash["files"].as_array().unwrap().len(), 1);
    // Meanwhile somebody renames folders on the laptop.
    laptop.change(&vec![
        rename(1, "swapped before"),
        rename(3, "swapped"),
        rename(7, "deleted"),
    ]);
    let restore = |path: &str, version: &Value, seen: &Value| {
        let ask = json!({ "path": path, "version": version, "seen": seen });
        browser.post("restore", &ask)
    };
    let answers = [
        restore(
            "swapped/x",
            &versions["versions"][1]["version"],
            &versions["seen"],
        ),
        restore("deleted/x", &trash["files"][0]["version"], &trash["seen"]),
    ];
    let now = [4, 8].map(|id| content_of(&mut laptop, id) == Some(content(b"another")));
    println!("folders: {answers:?}, untouched {now:?}");
    for id in [4, 8] {
        let versions = browser.json(&format!("versions/{id:032x}"));
        let sizes = versions["versions"].as_array().unwrap().iter();
        let is_there = sizes.map(|it| &it["size"]).any(|size| *size == 7);
        println!("the bytes of {id} are a version still: {is_there}");
        assert!(is_there, "LOST");
    }
    assert_eq!((answers, now), ([409, 409], [true, true]));
}

fn only_account(folder: &Path) -> PathBuf {
    let mut entries = fs::read_dir(folder).unwrap();
    let account = entries.find_map(|entry| {
        let path = entry.unwrap().path();
        path.is_dir().then_some(path)
    });
    account.unwrap()
}

/// As `one_account_does_not_take_all_threads` in `network.rs`, for the browser. The first one is there
/// to show that the test is right.
#[test]
fn uploads_of_one_account_do_not_take_all_threads() {
    let mut held_up = Vec::new();
    for what in ["versions", "upload"] {
        let place = empty_folder(&format!("again-threads-{what}"));
        create_account(&place, "ada");
        let process = Process::start(&place);
        let ada = Browser::new(&process, "ada");
        assert_eq!(ada.upload(1, "file", b"bytes"), 200);
        let laptop = Laptop::new(&process, "ada");
        let journal = only_account(&place).join("journal.sqlite");
        let journal = Connection::open(journal).unwrap();
        create_account(&place, "bob");
        let bob = Browser::new(&process, "bob");
        assert_eq!(bob.get("recent").0, 200);

        let (_, token) = client::login(&process.url(), "ada", PASSWORD, "another").unwrap();
        // SQLite waits 5 seconds for this, and the server has the journal meanwhile.
        journal.execute_batch("BEGIN IMMEDIATE").unwrap();
        for number in 1..=4 {
            let remote = Remote::new(&process.url(), &token);
            thread::spawn(move || {
                let _ = remote.sync(number, Cursor::START, &Batch::new());
            });
        }
        thread::sleep(Duration::from_millis(500));
        let requests: Vec<_> = (0..600)
            .map(|number| {
                let mut stream = TcpStream::connect(&process.address).unwrap();
                let head = match what {
                    "upload" => {
                        let place = at(100 + number, 0, &number.to_string());
                        let head = ada.head("POST /web/upload");
                        format!("{head}\r\nlagune-file: {place}\r\ncontent-length: 5")
                    }
                    _ => ada.head(&format!("GET /web/versions/{:032x}", 1)),
                };
                write!(stream, "{head}\r\nhost: cloud\r\n\r\n").unwrap();
                stream
            })
            .collect();
        thread::sleep(Duration::from_secs(1));
        let (sender, answer) = mpsc::channel();
        let start = Instant::now();
        thread::spawn(move || sender.send(bob.get("recent").0));
        let quick = answer.recv_timeout(Duration::from_secs(3));
        let answer = quick.or_else(|_| answer.recv_timeout(Duration::from_secs(60)));
        println!("{what}: bob {answer:?} after {:?}", start.elapsed());
        if quick != Ok(200) {
            held_up.push(what);
        }
        drop((requests, laptop, journal));
    }
    assert!(held_up.is_empty(), "{held_up:?}");
}

/// One of many, with an id as devices make them.
fn id_of(number: u128) -> u128 {
    let hash = blake3::hash(&number.to_le_bytes());
    u128::from_le_bytes(hash.as_bytes()[..16].try_into().unwrap())
}

/// A device that nobody has to hear from again, with its number and its token.
fn log_in(process: &Process, device: &str) -> (i64, protocol::Token, Remote) {
    let (number, token) = client::login(&process.url(), "ada", PASSWORD, device).unwrap();
    (number, token, Remote::new(&process.url(), &token))
}

/// Otherwise glibc keeps what each thread has given back. The image has musl, which does not.
fn quiet(place: &Path) -> Process {
    let mut command = Command::new("env");
    command.env("MALLOC_ARENA_MAX", "1");
    Process::start_with(command, place, "127.0.0.1:0", &[])
}

/// Asks for the whole journal and reads none of it.
fn asleep(process: &Process, token: &protocol::Token) -> TcpStream {
    let question = protocol::encode(&(0i64, Cursor::START, Batch::new()));
    let mut stream = TcpStream::connect(&process.address).unwrap();
    let (key, len) = (Hash::from_bytes(*token), question.len());
    let head = "POST /sync HTTP/1.1\r\nhost: cloud\r\nauthorization: Bearer";
    write!(stream, "{head} {key}\r\ncontent-length: {len}\r\n\r\n").unwrap();
    stream.write_all(&question).unwrap();
    stream
}

/// 200 files with usual names in each folder.
fn fill(remote: &Remote, files: u128) -> Cursor {
    let mut cursor = Cursor::START;
    let numbers: Vec<_> = (0..files).collect();
    for (request, part) in (1..).zip(numbers.chunks(50_000)) {
        let one = |&number: &u128| {
            let first = number - number % 200;
            if number == first {
                folder(id_of(number), 0, &format!("folder {number}"))
            } else {
                let name = format!("document {number:07} final.pdf");
                let (op, _) = file(id_of(number), id_of(first), &name, b"");
                (op, Vec::new())
            }
        };
        let entries = remote.sync(request, cursor, &part.iter().map(one).collect());
        cursor = cursor_after(cursor, &entries.unwrap());
    }
    cursor
}

/// So many changes with long names that not much of the journal is on its way to a device that does not read.
fn fill_with_names(remote: &Remote) {
    let mut cursor = Cursor::START;
    remote
        .sync(1, cursor, &vec![folder(7, 0, "first")])
        .unwrap();
    cursor = cursor_after(cursor, &remote.sync(0, cursor, &Batch::new()).unwrap());
    for part in 0..5 {
        let rename = |number: u32| {
            let (id, parent) = (FileId(7), FileId::ROOT);
            let name = format!("{part}{number:0254}");
            (Op::Move { id, parent, name }, Vec::new())
        };
        let entries = remote.sync(part + 2, cursor, &(0..50_000).map(rename).collect());
        cursor = cursor_after(cursor, &entries.unwrap());
    }
    remote.sync(9, cursor, &vec![delete(7)]).unwrap();
}

/// Its answer is the whole journal, and nobody knows when it reads that.
#[test]
fn a_device_that_does_not_read_holds_up_no_other_one() {
    let place = empty_folder("review-asleep");
    create_account(&place, "ada");
    let process = quiet(&place);
    let (_, token, first) = log_in(&process, "first");
    let chunk = first.put(&random_bytes(1, 1024 * 1024)).unwrap();
    let mut cursor = fill(&first, 700_000);
    let [before, _] = memory(&process);
    let asleep = [(); 3].map(|()| asleep(&process, &token));
    thread::sleep(Duration::from_secs(5));
    let (_, _, new) = log_in(&process, "new");
    let start = Instant::now();
    let all = thread::spawn(move || {
        // It is more than a device takes at once.
        let (mut cursor, mut count) = (Cursor::START, 0);
        for number in 1.. {
            let entries = new.sync(number, cursor, &Batch::new()).unwrap();
            assert!(!entries.is_empty(), "there are only {count} entries");
            cursor = cursor_after(cursor, &entries);
            count += entries.len();
            if count >= 700_000 {
                break;
            }
        }
    });
    // What happens meanwhile does not come into the middle of it.
    for number in 700_000u32.. {
        if all.is_finished() {
            break;
        }
        let one = folder(id_of(number.into()), 0, &format!("new {number}"));
        let entries = first.sync(number.into(), cursor, &vec![one]).unwrap();
        cursor = cursor_after(cursor, &entries);
    }
    println!("new device: {:?}", start.elapsed());
    all.join().unwrap();
    let start = Instant::now();
    assert_eq!(first.get(&chunk).unwrap().len(), 1024 * 1024);
    let waited = start.elapsed();
    assert!(waited < Duration::from_secs(5), "{waited:?}");
    // The whole journal is 75 MB.
    let [now, most] = memory(&process);
    println!("{before} MB before, {now} now, at most {most}");
    assert!(now < before + 64, "{before} MB, then {now}");
    drop(asleep);
}

/// The first syncs of new devices that do not read them.
#[test]
fn syncs_that_nobody_reads_do_not_take_all_memory() {
    let place = empty_folder("review-unread");
    create_account(&place, "ada");
    let process = quiet(&place);
    let (_, token, first) = log_in(&process, "first");
    let one = |id| folder(id, 0, &format!("{id:0250}"));
    first
        .sync(1, Cursor::START, &(1..=40_000).map(one).collect())
        .unwrap();
    println!("before: {:?} MB", memory(&process));
    let open: Vec<_> = (0..40).map(|_| asleep(&process, &token)).collect();
    thread::sleep(Duration::from_secs(10));
    let [now, most] = memory(&process);
    println!("40 syncs that nobody reads: {now} MB, at most {most}");
    drop(open);
    assert!(most < 256, "{most} MB");
}

/// Whoever runs the server would look for the reason in the network otherwise.
#[test]
fn the_log_says_why_an_answer_broke_off() {
    let place = empty_folder("review-broken");
    create_account(&place, "ada");
    let log = place.join("log");
    let mut command = Command::new("env");
    command.stderr(fs::File::create(&log).unwrap());
    let process = Process::start_with(command, &place, "127.0.0.1:0", &[]);
    let (_, _, remote) = log_in(&process, "first");
    let one = |id| folder(id, 0, &format!("{id:0250}"));
    let batch = (1..=5_000).map(one).collect();
    remote.sync(1, Cursor::START, &batch).unwrap();
    let journal = only_account(&place).join("journal.sqlite");
    let journal = Connection::open(journal).unwrap();
    let damage = "UPDATE journal SET op = 'lost' WHERE entry = 5000";
    journal.execute(damage, ()).unwrap();
    let answer = remote.sync(0, Cursor::START, &Batch::new());
    assert!(answer.is_err());
    let said = fs::read_to_string(&log).unwrap();
    assert!(said.contains("unknown operation"), "{said}");
}

/// Programs that save again and again do not fill the trash, because nobody sees any of that there.
#[test]
fn saving_hides_nothing_that_was_deleted() {
    let place = empty_folder("review-saves");
    create_account(&place, "ada");
    let process = quiet(&place);
    let browser = Browser::new(&process, "ada");
    let mut laptop = Laptop::new(&process, "ada");
    for bytes in [&b"thesis"[..], b"one", b"two"] {
        laptop.remote.put(bytes).unwrap();
    }
    let depth = 15;
    let above = (1..=depth).map(|id| folder(id, id - 1, &"d".repeat(250)));
    let more = [
        file(100, 0, "thesis.pdf", b"thesis"),
        file(1_000, depth, "saved", b"one"),
    ];
    laptop.change(&above.chain(more).collect());
    laptop.change(&vec![delete(100)]);
    let saves = (1_000..11_000).flat_map(|id| {
        let bytes: &[u8] = if id % 2 == 0 { b"two" } else { b"one" };
        [delete(id), file(id + 1, depth, "saved", bytes)]
    });
    laptop.change(&saves.collect());
    let list = browser.json("deleted");
    let names = list["files"].as_array().unwrap().iter();
    let names: Vec<_> = names.map(|it| it["path"].as_str().unwrap().len()).collect();
    println!("{} files, left out {}", names.len(), list["left_out"]);
    println!(
        "the program: {} files",
        laptop.remote.deleted().unwrap().len()
    );
    assert_eq!(names, ["thesis.pdf".len()]);
    assert_eq!(list["left_out"], Value::Null);
}

/// The oldest ones are not in the list, but the folder is, and brings all of them back.
#[test]
fn a_folder_comes_back_whole() {
    let place = empty_folder("review-whole");
    create_account(&place, "ada");
    let process = quiet(&place);
    let browser = Browser::new(&process, "ada");
    let mut laptop = Laptop::new(&process, "ada");
    laptop.remote.put(b"bytes").unwrap();
    let (depth, files) = (15, 12_000);
    let above = (1..=depth).map(|id| folder(id, id - 1, &"d".repeat(250)));
    let inside = (0..files).map(|id| file(1_000 + id, depth, &format!("{id:0200}"), b"bytes"));
    laptop.change(&above.chain(inside).collect());
    assert_eq!(browser.post("delete", &after(&browser.seen(), 1)), 200);
    let list = browser.json("deleted");
    let shown = list["files"].as_array().unwrap().len();
    let folders = list["folders"].as_array().unwrap();
    println!(
        "{shown} files, {} left out, {} folders",
        list["left_out"],
        folders.len()
    );
    assert_eq!(folders[0]["files"], json!(files as u64));
    let head = browser.head("GET /web/deleted");
    let ask = |_| {
        let mut stream = TcpStream::connect(&process.address).unwrap();
        write!(stream, "{head}\r\nhost: cloud\r\n\r\n").unwrap();
        stream
    };
    let open: Vec<_> = (0..40).map(ask).collect();
    thread::sleep(Duration::from_millis(500));
    let start = Instant::now();
    let deletion = json!({ "deletion": folders[0]["deletion"] });
    let status = browser.post("undelete", &deletion);
    println!(
        "undelete behind 40 windows: {status} after {:?}",
        start.elapsed()
    );
    assert_eq!(status, 200);
    drop(open);
    laptop.sync(&Batch::new());
    let back = laptop
        .tree
        .iter()
        .filter(|(_, node)| node.kind != Kind::Folder);
    assert_eq!(back.count() as u128, files);
    assert_eq!(browser.post("undelete", &deletion), 200);
    assert_eq!(laptop.sync(&Batch::new()), 0);
    let start = Instant::now();
    assert_eq!(browser.get("deleted").0, 200);
    println!("the list when all are gone: {:?}", start.elapsed());
}

/// The server has done it, but has no memory for the answer.
#[test]
fn a_change_without_an_answer_is_no_conflict() {
    let place = empty_folder("review-busy");
    let [data, state, synced] = ["data", "state", "synced"].map(|name| place.join(name));
    fs::create_dir(&data).unwrap();
    fs::create_dir(&synced).unwrap();
    create_account(&data, "ada");
    let process = quiet(&data);
    let (_, token, first) = log_in(&process, "first");
    fill_with_names(&first);
    let (number, _, own) = log_in(&process, "own");
    let mut device = client::Device::open(&state, &synced, own, number).unwrap();
    let files = 1_000;
    let at = |number: usize| synced.join(format!("{:0100}", number % files));
    for number in 0..files {
        fs::write(at(number), format!("content {number}")).unwrap();
    }
    device.sync().unwrap();
    let before = first.sync(0, Cursor::START, &Batch::new()).unwrap().len();
    // Each gets the name of the next one, and the last one that of the first.
    let aside = place.join("aside");
    fs::rename(at(files - 1), &aside).unwrap();
    for number in (0..files - 1).rev() {
        fs::rename(at(number), at(number + 1)).unwrap();
    }
    fs::rename(&aside, at(0)).unwrap();
    let streams = [(); 32].map(|()| asleep(&process, &token));
    thread::sleep(Duration::from_secs(6));
    let start = Instant::now();
    let first_try = device.sync();
    println!("first try: {first_try:?} after {:?}", start.elapsed());
    assert!(first_try.is_err());
    drop(streams);
    device.sync().unwrap();
    let after = first.sync(0, Cursor::START, &Batch::new()).unwrap().len();
    println!("{} new entries", after - before);
    let names = fs::read_dir(&synced).unwrap();
    let names = names.map(|it| it.unwrap().file_name().into_string().unwrap());
    let names: Vec<_> = names.filter(|it| !it.starts_with('.')).collect();
    assert_eq!(names.len(), files);
    for number in 0..files {
        let content = fs::read_to_string(at(number + 1)).unwrap();
        assert_eq!(content, format!("content {number}"));
    }
    assert!(after - before <= files + 1);
}

#[test]
fn whoever_signs_out_while_waiting_gets_nothing() {
    let place = empty_folder("review-signed-out");
    create_account(&place, "ada");
    let process = quiet(&place);
    let (_, token, first) = log_in(&process, "first");
    fill_with_names(&first);
    let (number, _, thief) = log_in(&process, "thief");
    let streams = [(); 32].map(|()| asleep(&process, &token));
    thread::sleep(Duration::from_secs(6));
    let same = thief.clone();
    let waits = thread::spawn(move || same.sync(1, Cursor::START, &Batch::new()));
    thread::sleep(Duration::from_secs(2));
    assert!(!waits.is_finished());
    thief.revoke(number).unwrap();
    drop(streams);
    let answer = waits.join().unwrap().map(|it| it.len());
    println!("{answer:?}");
    assert!(matches!(
        answer,
        Err(client::Error::Refused(protocol::Refusal::Denied))
    ));
}

/// Of a file that some program saves all the time. For each version there is a question to the database, so
/// all of the lists would grow at the same time.
#[test]
fn only_one_list_of_versions_is_made_at_a_time() {
    let place = empty_folder("review-versions");
    create_account(&place, "ada");
    let process = quiet(&place);
    let browser = Browser::new(&process, "ada");
    let mut laptop = Laptop::new(&process, "ada");
    let hashes = [b"one", b"two"].map(|bytes| laptop.remote.put(bytes).unwrap());
    laptop.change(&vec![file(1, 0, "log", b"one")]);
    let edits = (1..=100_000).map(|number| {
        let hash = hashes[number % 2];
        let (id, content) = (FileId(1), Content(hash.into()));
        (Op::Edit { id, content }, vec![hash])
    });
    laptop.change(&edits.collect());
    let head = browser.head(&format!("GET /web/versions/{:032x}", 1));
    let ask = |_| {
        let mut stream = TcpStream::connect(&process.address).unwrap();
        write!(stream, "{head}\r\nhost: cloud\r\n\r\n").unwrap();
        stream
    };
    let open: Vec<_> = (0..40).map(ask).collect();
    thread::sleep(Duration::from_secs(15));
    let [now, most] = memory(&process);
    println!("40 lists of 100,000 versions: {now} MB, at most {most}");
    drop(open);
    assert!(most < 256, "{most} MB");
}
