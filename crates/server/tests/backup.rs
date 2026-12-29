//! Backups while the server goes on, what comes back from them, and what `verify` finds.

mod common;
#[path = "common/cursor.rs"]
mod cursor;
#[path = "common/lock.rs"]
mod lock;
#[path = "common/strace.rs"]
mod strace;

use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    fs::{self, File},
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Output},
    sync::atomic::{AtomicBool, AtomicI64, Ordering},
    thread,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use client::{Device, Remote};
use common::{PASSWORD, Process, create_account, empty_folder};
use cursor::cursor_after;
use engine::{Content, FileId, Kind, Op, Tree};
use lock::wait_for_lock;
use oorandom::Rand64;
use protocol::{Batch, Cursor, Refusal};
use rusqlite::Connection;
use server::{Accounts, Error, Request, Server};

/// In seconds. Longer than any garbage stays.
const LATER: i64 = 100 * 24 * 60 * 60;

fn now() -> i64 {
    let since = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    since.as_secs().cast_signed()
}

fn run(what: &str, folders: &[&Path]) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_lagune-server"));
    command.arg(what).args(folders).output().unwrap()
}

fn back_up(server: &Path, copy: &Path) {
    let output = run("backup", &[server, copy]);
    assert!(output.status.success(), "{output:?}");
}

/// Every problem that `verify` finds.
fn verify(folder: &Path) -> Vec<String> {
    let output = run("verify", &[folder]);
    let text = String::from_utf8(output.stdout).unwrap();
    let mut lines: Vec<_> = text.lines().map(String::from).collect();
    let last = lines.pop().unwrap_or_default();
    assert!(last.starts_with("accounts: "), "{text}");
    assert_eq!(output.status.success(), lines.is_empty());
    lines
}

fn assert_whole(folder: &Path) {
    assert_eq!(verify(folder), [""; 0]);
}

fn copy_folder(from: &Path, to: &Path) {
    let _ = fs::remove_dir_all(to);
    let copied = Command::new("cp").arg("-a").args([from, to]).status();
    assert!(copied.unwrap().success());
}

/// A server with the account `ada`, an empty folder for a backup, and one for everything else.
fn start(test: &str) -> (PathBuf, PathBuf, PathBuf) {
    let folder = empty_folder(test);
    let [server, copy] = ["server", "copy"].map(|name| folder.join(name));
    fs::create_dir(&server).unwrap();
    fs::create_dir(&copy).unwrap();
    create_account(&server, "ada");
    (server, copy, folder)
}

/// The folder of the only account.
fn account(server: &Path) -> PathBuf {
    let entries = fs::read_dir(server).unwrap().map(|it| it.unwrap().path());
    entries.into_iter().find(|path| path.is_dir()).unwrap()
}

fn content(chunks: &[&[u8]]) -> Content {
    Content(blake3::hash(&chunks.concat()).into())
}

fn create(id: u128, parent: FileId, name: &str, kind: Kind) -> Op {
    let (id, name) = (FileId(id), name.into());
    Op::Create {
        id,
        parent,
        name,
        kind,
    }
}

/// Sends operations like a device, each with the chunks of its file.
struct Sender<'a> {
    server: &'a Server,
    device: i64,
    number: i64,
    cursor: Cursor,
}

impl<'a> Sender<'a> {
    fn new(server: &'a Server, device: i64) -> Self {
        Self {
            server,
            device,
            number: 0,
            cursor: Cursor::START,
        }
    }

    fn send(&mut self, op: Op, chunks: &[&[u8]]) {
        let hashes: Vec<_> = chunks.iter().map(|chunk| blake3::hash(chunk)).collect();
        loop {
            for chunk in chunks {
                self.server.store.put(chunk).unwrap();
            }
            self.number += 1;
            let request = Request {
                device: self.device,
                number: self.number,
                cursor: self.cursor,
                batch: vec![(op.clone(), hashes.clone())],
            };
            match self.server.handle(&request) {
                Ok(entries) => {
                    self.cursor = cursor_after(self.cursor, &entries);
                    return;
                }
                // The collection was faster, because the test lets months pass in between.
                Err(Error::Refused(Refusal::Missing(_))) => {}
                Err(error) => panic!("{error:?}"),
            }
        }
    }
}

fn journal(server: &Server) -> Vec<(i64, Op)> {
    let request = Request {
        device: 1,
        number: 1,
        cursor: Cursor::START,
        batch: Batch::new(),
    };
    server.handle(&request).unwrap()
}

/// Reads all versions as a server does that starts with the backup, without relying on `verify`. Returns
/// the journal, and how many versions are gone because they were old.
fn read_all(copy: &Path, restored: &Path) -> (Vec<(i64, Op)>, usize) {
    copy_folder(copy, restored);
    let accounts = Accounts::open(restored).unwrap();
    let token = accounts.login("ada", PASSWORD, "observer").unwrap();
    let (_, server) = accounts.enter(&token).unwrap();
    let entries = journal(&server);
    let (mut tree, mut gone) = (Tree::default(), HashSet::new());
    for (_, op) in &entries {
        tree.apply(op).unwrap();
        let Some(content) = op.content() else {
            continue;
        };
        let Some(chunks) = server.chunks(content).unwrap() else {
            gone.insert(content.0);
            continue;
        };
        let chunks = chunks.iter().map(|chunk| server.store.get(chunk).unwrap());
        let bytes = chunks.collect::<Vec<_>>().concat();
        assert_eq!(blake3::hash(&bytes), content.0);
    }
    for (_, node) in tree.iter() {
        if let Kind::File(content) = node.kind {
            assert!(!gone.contains(&content.0), "{} is gone", node.name);
        }
    }
    (entries, gone.len())
}

/// Ends the other threads, also if the test fails.
struct Ends<'a>(&'a AtomicBool);

impl Drop for Ends<'_> {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

/// Everything at once: a device sends, old versions go, accounts come and get new passwords.
#[test]
fn a_backup_is_whole_whatever_the_server_does_meanwhile() {
    let (folder, copy, rest) = start("backup-meanwhile");
    let accounts = Accounts::open(&folder).unwrap();
    let token = accounts.login("ada", PASSWORD, "laptop").unwrap();
    let (device, server) = accounts.enter(&token).unwrap();
    let (is_over, sent) = (AtomicBool::new(false), AtomicI64::new(0));
    let goes_on = || !is_over.load(Ordering::Relaxed);
    let mut gone = 0;
    thread::scope(|scope| {
        scope.spawn(|| {
            let mut random = Rand64::new(1);
            let mut sender = Sender::new(&server, device);
            for step in 0u128.. {
                if !goes_on() {
                    return;
                }
                // Others have the first one too, or had it before.
                let shared = random.rand_range(0..20).to_string();
                let own = format!("own {step}");
                let chunks = [shared.as_bytes(), own.as_bytes()];
                let (id, content) = (step % 10 + 1, content(&chunks));
                let op = match step {
                    0..10 => create(id, FileId::ROOT, &own, Kind::File(content)),
                    _ => Op::Edit {
                        id: FileId(id),
                        content,
                    },
                };
                sender.send(op, &chunks);
                sent.store(sender.cursor.seen, Ordering::Relaxed);
            }
        });
        scope.spawn(|| {
            let mut time = now();
            while goes_on() {
                time += LATER;
                server.collect(time, Some(0)).unwrap();
                thread::sleep(Duration::from_millis(20));
            }
        });
        scope.spawn(|| {
            for number in 0u32.. {
                if !goes_on() {
                    return;
                }
                accounts.create(&number.to_string(), PASSWORD).unwrap();
                accounts.set_password("ada", PASSWORD, false).unwrap();
            }
        });
        let _ends = Ends(&is_over);
        while sent.load(Ordering::Relaxed) < 100 {
            thread::sleep(Duration::from_millis(1));
        }
        for _ in 0..8 {
            let known = sent.load(Ordering::Relaxed);
            back_up(&folder, &copy);
            assert_whole(&copy);
            let (entries, old) = read_all(&copy, &rest.join("restored"));
            assert!(i64::try_from(entries.len()).unwrap() >= known);
            assert!(journal(&server).starts_with(&entries));
            gone += old;
            // What goes at this moment is no problem either.
            assert_whole(&folder);
        }
    });
    assert!(gone > 0, "no old version went");
}

/// The backup has read which versions there are, and then the server lets one of them go.
#[test]
fn a_version_that_goes_during_a_backup_does_not_stop_it() {
    let (folder, copy, _) = start("backup-goes");
    let account = account(&folder);
    let server = Server::open(&account).unwrap();
    // The backup reads the contents in the order of their hashes.
    let mut chunks = [&b"one"[..], b"other"];
    chunks.sort_by_key(|chunk| *blake3::hash(chunk).as_bytes());
    let [slow, old] = chunks;
    let mut sender = Sender::new(&server, 1);
    for (id, chunk) in [(1, slow), (2, old)] {
        let kind = Kind::File(content(&[chunk]));
        sender.send(create(id, FileId::ROOT, &id.to_string(), kind), &[chunk]);
    }
    let edit = Op::Edit {
        id: FileId(2),
        content: content(&[slow]),
    };
    sender.send(edit, &[slow]);
    server.collect(now() + LATER, Some(0)).unwrap();

    // The backup waits for its bytes until somebody writes them.
    let name = blake3::hash(slow).to_string();
    let place = account.join(&name[..2]).join(&name);
    fs::remove_file(&place).unwrap();
    let made = Command::new("mkfifo").arg(&place).status().unwrap();
    assert!(made.success());
    thread::scope(|scope| {
        let backup = scope.spawn(|| back_up(&folder, &copy));
        let mut place = File::options().write(true).open(&place).unwrap();
        server.collect(now() + 2 * LATER, Some(0)).unwrap();
        assert!(server.store.get(&blake3::hash(old)).is_err());
        place.write_all(slow).unwrap();
        drop(place);
        backup.join().unwrap();
    });
    assert_whole(&copy);
}

/// The files in the synced folder itself.
fn files(synced: &Path) -> BTreeMap<String, Vec<u8>> {
    let entries = fs::read_dir(synced).unwrap().map(Result::unwrap);
    let files = entries.filter(|entry| entry.file_type().unwrap().is_file());
    let read = |entry: fs::DirEntry| {
        let name = entry.file_name().into_string().unwrap();
        (name, fs::read(entry.path()).unwrap())
    };
    files.map(read).collect()
}

/// The disk of the server is lost while two computers use it.
#[test]
fn everything_comes_back_from_a_backup_and_the_devices() {
    let (server, copy, folder) = start("backup-restored");
    let process = Process::start(&server);
    let (address, url) = (process.address.clone(), process.url());
    let mut computers = ["laptop", "desktop"].map(|name| {
        let (number, token) = client::login(&url, "ada", PASSWORD, name).unwrap();
        let [state, synced] = ["state", "synced"].map(|it| folder.join(name).join(it));
        fs::create_dir_all(&synced).unwrap();
        let remote = Remote::new(&url, &token);
        let device = Device::open(&state, &synced, remote.clone(), number).unwrap();
        (device, synced, remote)
    });
    let [(laptop, on_laptop, remote), (desktop, on_desktop, _)] = &mut computers;

    // More than one chunk each.
    let mut random = Rand64::new(1);
    let mut large = || -> Vec<u8> { (0..3_000_000).map(|_| random.rand_u64() as u8).collect() };
    for name in ["edited", "deleted", "stays"] {
        fs::write(on_laptop.join(name), large()).unwrap();
    }
    laptop.sync().unwrap();
    let is_over = AtomicBool::new(false);
    thread::scope(|scope| {
        scope.spawn(|| {
            let _ends = Ends(&is_over);
            for step in 0..20 {
                fs::write(on_laptop.join(format!("{step}")), large()).unwrap();
                fs::write(on_laptop.join("edited"), format!("{step}")).unwrap();
                laptop.sync().unwrap();
            }
        });
        while !is_over.load(Ordering::Relaxed) {
            back_up(&server, &copy);
        }
    });
    let (entries, _) = read_all(&copy, &folder.join("restored"));
    fs::remove_file(on_laptop.join("deleted")).unwrap();
    fs::write(on_laptop.join("newer"), large()).unwrap();
    laptop.sync().unwrap();
    desktop.sync().unwrap();
    fs::write(on_desktop.join("newer too"), "newer too").unwrap();
    desktop.sync().unwrap();
    fs::write(on_desktop.join("not sent yet"), "not sent yet").unwrap();
    let mut expected = files(on_laptop);
    expected.extend(files(on_desktop));

    drop(process);
    copy_folder(&copy, &server);
    let _process = Process::start_at(&server, &address);
    for _ in 0..2 {
        for device in [&mut *laptop, &mut *desktop] {
            // The first request can get lost, because the system is late to say that the old connection
            // has ended.
            let result = match device.sync() {
                Err(client::Error::Failed(_)) => device.sync(),
                result => result,
            };
            result.unwrap();
        }
    }
    assert!(!expected.contains_key("deleted"));
    for synced in [on_laptop, on_desktop] {
        let found = files(synced);
        assert!(found == expected, "{:?}", found.keys());
    }
    for content in entries.iter().filter_map(|(_, op)| op.content()) {
        let chunks = remote.chunks(content).unwrap().unwrap();
        let bytes: Vec<_> = chunks.iter().map(|it| remote.get(it).unwrap()).collect();
        assert_eq!(blake3::hash(&bytes.concat()), content.0);
    }
    assert_whole(&server);
}

fn entries_in(folder: &Path) -> i64 {
    let journal = Connection::open(account(folder).join("journal.sqlite")).unwrap();
    let count = journal.query_row("SELECT count(*) FROM journal", (), |row| row.get(0));
    count.unwrap()
}

/// A kill does not show this, only a power failure would: whatever gets its name is on the disk already,
/// and a database gets it after everything else has.
fn check_order(trace: &str) {
    let (mut safe, mut unsafe_folders) = (BTreeSet::new(), BTreeSet::new());
    let folder_of = |path: &str| path.rsplit_once('/').unwrap().0.to_owned();
    let mut databases = 0;
    for line in trace.lines() {
        let open_file = line.split(['<', '>']).nth(1).unwrap_or_default();
        let mut names = line.split('"').skip(1).step_by(2);
        match line.split_once('(').unwrap().0 {
            "fsync" => {
                safe.insert(open_file);
                unsafe_folders.remove(open_file);
            }
            "mkdir" if line.ends_with(" = 0") => {
                unsafe_folders.insert(folder_of(names.next().unwrap()));
            }
            "rename" => {
                assert!(safe.contains(names.next().unwrap()), "{line}");
                let name = names.next().unwrap();
                if name.ends_with(".sqlite") {
                    databases += 1;
                    assert!(unsafe_folders.is_empty(), "{unsafe_folders:?}, {line}");
                }
                unsafe_folders.insert(folder_of(name));
            }
            _ => _ = safe.remove(open_file),
        }
    }
    assert_eq!(databases, 2, "{trace}");
    assert!(unsafe_folders.is_empty(), "{unsafe_folders:?}");
}

/// Kills the backup at each of its writes, or lets the write fail. The one from before is still good, and
/// the next one goes on.
#[test]
fn a_backup_that_breaks_off_leaves_a_whole_one() {
    let (folder, good, rest) = start("backup-kills");
    // As with a running server. Otherwise the first of several backups at once would write more than the
    // others.
    let _accounts = Accounts::open(&folder).unwrap();
    let server = Server::open(&account(&folder)).unwrap();
    let mut sender = Sender::new(&server, 1);
    let first = [&b"some "[..], b"bytes"];
    let kind = Kind::File(content(&first));
    sender.send(create(1, FileId::ROOT, "a", kind), &first);
    let back_up_with = |copy: &Path, fault: &str| {
        let trace = copy.with_extension("trace");
        let mut command = Command::new("strace");
        command.args(["-qq", "-y", "-o"]).arg(&trace);
        command.args(["-e", &format!("trace={}", strace::WRITES)]);
        command.args(["-e", fault]);
        command.args([env!("CARGO_BIN_EXE_lagune-server"), "backup"]);
        let output = command.args([folder.as_path(), copy]).output();
        output.expect("this test needs strace").status.success()
    };
    let no_fault = "signal=none";
    assert!(back_up_with(&good, no_fault));
    check_order(&fs::read_to_string(good.with_extension("trace")).unwrap());
    let old = entries_in(&good);

    let second = [&b"other "[..], b"bytes"];
    let edit = Op::Edit {
        id: FileId(1),
        content: content(&second),
    };
    sender.send(edit, &second);
    let traced = rest.join("traced");
    copy_folder(&good, &traced);
    assert!(back_up_with(&traced, no_fault));
    let new = entries_in(&traced);
    assert_eq!((old, new), (1, 2));

    let mut counts = strace::count(&traced.with_extension("trace"));
    // These are the 256 folders for chunks, which are there already.
    counts.remove("mkdir");
    for call in ["pwrite64", "fsync", "rename"] {
        assert!(counts.contains_key(call), "no {call} in {counts:?}");
    }
    strace::try_all(&counts, |thread, fault| {
        let copy = rest.join(format!("copy-{thread}"));
        copy_folder(&good, &copy);
        let is_done = back_up_with(&copy, fault);
        assert!(!(is_done && fault.contains("KILL")), "not killed");
        assert_whole(&copy);
        let entries = entries_in(&copy);
        assert!(entries == new || entries == old && !is_done, "{entries}");
        back_up(&folder, &copy);
        assert_whole(&copy);
        assert_eq!(entries_in(&copy), new);
    });
}

/// Every file in `folder` with its bytes, but not what SQLite needs beside a database to read it.
fn everything_in(folder: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut found = BTreeMap::new();
    for entry in fs::read_dir(folder).unwrap().map(Result::unwrap) {
        let path = entry.path();
        if path.is_dir() {
            found.append(&mut everything_in(&path));
        } else if !path.to_str().unwrap().ends_with("-shm") {
            let bytes = fs::read(&path).unwrap();
            found.insert(path, bytes);
        }
    }
    found.retain(|path, bytes| !(bytes.is_empty() && path.to_str().unwrap().ends_with("-wal")));
    found
}

#[test]
fn verify_names_every_version_that_is_not_whole() {
    let (folder, copy, rest) = start("backup-verify");
    let account = account(&folder);
    let server = Server::open(&account).unwrap();
    let mut sender = Sender::new(&server, 1);
    let file = |chunks: &[&[u8]]| Kind::File(content(chunks));
    let (folder_id, cat) = (FileId(1), [&b"a "[..], b"cat"]);
    sender.send(create(1, FileId::ROOT, "photos", Kind::Folder), &[]);
    sender.send(create(2, folder_id, "cat.jpg", file(&cat)), &cat);
    let edit = Op::Edit {
        id: FileId(2),
        content: content(&[b"a ", b"better cat"]),
    };
    sender.send(edit, &[b"a ", b"better cat"]);
    sender.send(create(3, folder_id, "dog", file(&[b"dog"])), &[b"dog"]);
    let rename = Op::Move {
        id: FileId(3),
        parent: FileId::ROOT,
        name: "Hund".into(),
    };
    sender.send(rename, &[]);
    sender.send(create(4, FileId::ROOT, "old", file(&[b"old"])), &[b"old"]);
    sender.send(Op::Delete { id: FileId(4) }, &[]);
    drop(server);
    assert_whole(&folder);
    back_up(&folder, &copy);

    let place = |chunk: &[u8]| {
        let name = blake3::hash(chunk).to_string();
        account.join(&name[..2]).join(name)
    };
    fs::write(place(b"cat"), "cut").unwrap();
    fs::remove_file(place(b"dog")).unwrap();
    // The backup has these from before.
    back_up(&folder, &copy);
    assert_whole(&copy);
    let new = rest.join("new");
    fs::create_dir(&new).unwrap();
    let output = run("backup", &[&folder, &new]);
    let message = String::from_utf8(output.stderr).unwrap();
    assert!(message.starts_with("2 files or versions"), "{message}");
    let mut expected = vec![
        "\"ada\": \"Hund\", version 4, as it is now, is not whole any more",
        "\"ada\": \"photos/cat.jpg\", version 2 is not whole any more",
    ];
    assert!(!output.status.success());
    assert_eq!(verify(&new), expected);

    let journal = Connection::open(account.join("journal.sqlite")).unwrap();
    let old = content(&[b"old"]).0;
    let deleted = journal.execute("DELETE FROM contents WHERE content = ?1", [old]);
    assert_eq!(deleted.unwrap(), 1);
    drop(journal);
    expected.insert(0, "\"ada\": \"old\", version 6 is not whole any more");
    let before = everything_in(&folder);
    assert_eq!(verify(&folder), expected);
    assert!(everything_in(&folder) == before);
    // The one in the backup still knows what the version is made of.
    assert!(!run("backup", &[&folder, &copy]).status.success());
    assert_whole(&copy);
}

/// Somebody has set up the server anew, or restored an old backup, and the next one runs by itself.
#[test]
fn a_backup_of_something_else_is_never_replaced() {
    let (folder, copy, rest) = start("backup-of-another");
    let old = rest.join("old");
    let path = account(&folder);
    let send = |id: u128| {
        let open = || match Server::open(&path) {
            Err(Error::Storage(error)) => Err(error),
            server => Ok(server.unwrap()),
        };
        let server = wait_for_lock(open).unwrap();
        let mut sender = Sender::new(&server, id.try_into().unwrap());
        sender.cursor = cursor_after(Cursor::START, &journal(&server));
        let op = create(id, FileId::ROOT, &id.to_string(), Kind::Folder);
        sender.send(op, &[]);
    };
    send(2);
    copy_folder(&folder, &old);
    send(3);
    back_up(&folder, &copy);
    let databases = [
        copy.join("accounts.sqlite"),
        account(&copy).join("journal.sqlite"),
    ];
    let read = || databases.each_ref().map(|path| fs::read(path).unwrap());
    let before = read();
    let is_refused = |server: &Path| {
        let output = run("backup", &[server, &copy]);
        let message = String::from_utf8(output.stderr).unwrap();
        assert!(!output.status.success());
        assert!(message.contains("does not have"), "{message}");
        assert!(read() == before);
    };
    is_refused(&old);
    // As long as before by now, but with something else in it.
    let journal = Connection::open(account(&old).join("journal.sqlite")).unwrap();
    let more =
        "INSERT INTO journal SELECT 2, 9, op, x'09', parent, '9', content, time FROM journal";
    assert_eq!(journal.execute(more, ()).unwrap(), 1);
    drop(journal);
    is_refused(&old);
    let (another, ..) = start("backup-another");
    is_refused(&another);

    let journal = path.join("journal.sqlite");
    fs::remove_file(journal).unwrap();
    assert!(!run("backup", &[&folder, &copy]).status.success());
    assert!(!verify(&folder).is_empty());
    assert_whole(&copy);
    // It would take the chunks of the server for its own.
    for within in [&folder, &path] {
        let output = run("backup", &[&folder, within]);
        let message = String::from_utf8(output.stderr).unwrap();
        assert!(message.contains("in the folder of the server"), "{message}");
    }
}
