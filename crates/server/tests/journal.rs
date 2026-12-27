//! Every test runs twice: in this process, and over the network with the real program.

mod common;

use std::{
    collections::HashMap,
    fs,
    io::ErrorKind,
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant},
};

use blake3::Hash;
use client::Remote;
use common::{PASSWORD, Process, create_account, empty_folder};
use engine::{Content, FileId, Kind, Op};
use protocol::{Cursor, Refusal, Token};
use server::{Error, Request, Server};

/// A server as its devices see it. They have the numbers 1, 2 and 3.
trait Devices {
    fn handle(&mut self, request: &Request) -> Result<Vec<(i64, Op)>, Refusal>;
    fn put(&self, bytes: &[u8]) -> Hash;
    fn chunks(&self, content: Content) -> Option<Vec<Hash>>;
    /// The whole journal, with the numbers that the server gave the devices.
    fn entries(&self) -> Vec<(i64, Op)>;
    fn restart(&mut self);
    /// Where the chunks are.
    fn store(&self) -> &Path;
}

struct InProcess {
    folder: PathBuf,
    /// `None` only while it restarts.
    server: Option<Server>,
}

impl InProcess {
    fn open(test: &str) -> Box<dyn Devices> {
        let folder = empty_folder(test);
        let server = Some(Server::open(&folder).unwrap());
        Box::new(Self { folder, server })
    }

    fn server(&self) -> &Server {
        self.server.as_ref().unwrap()
    }
}

impl Devices for InProcess {
    fn handle(&mut self, request: &Request) -> Result<Vec<(i64, Op)>, Refusal> {
        match self.server().handle(request) {
            Err(Error::Refused(refusal)) => Err(refusal),
            result => Ok(result.unwrap()),
        }
    }

    fn put(&self, bytes: &[u8]) -> Hash {
        self.server().store.put(bytes).unwrap()
    }

    fn chunks(&self, content: Content) -> Option<Vec<Hash>> {
        self.server().chunks(content).unwrap()
    }

    fn entries(&self) -> Vec<(i64, Op)> {
        let entries = self.server().handle(&request(1, 0, Cursor::START, &[]));
        entries.unwrap()
    }

    fn restart(&mut self) {
        self.server = None;
        // A process that another test has just started has a copy of the lock for a moment.
        let start = Instant::now();
        let is_locked = |error: &Error| {
            let Error::Storage(error) = error else {
                return false;
            };
            error.kind() == ErrorKind::WouldBlock
        };
        self.server = loop {
            match Server::open(&self.folder) {
                Err(error) if is_locked(&error) && start.elapsed() < Duration::from_secs(10) => {
                    thread::sleep(Duration::from_millis(1));
                }
                server => break Some(server.unwrap()),
            }
        };
    }

    fn store(&self) -> &Path {
        &self.folder
    }
}

struct OverTheNetwork {
    folder: PathBuf,
    account: PathBuf,
    process: Option<Process>,
    remotes: Vec<Remote>,
    tokens: Vec<Token>,
    /// By the number that the server gave the device.
    numbers: HashMap<i64, i64>,
}

impl OverTheNetwork {
    fn open(test: &str) -> Box<dyn Devices> {
        let folder = empty_folder(&format!("{test}-network"));
        create_account(&folder, "ada");
        let mut folders = fs::read_dir(&folder).unwrap().map(|e| e.unwrap().path());
        let account = folders.find(|path| path.is_dir()).unwrap();
        let process = Process::start(&folder);
        let mut tokens = Vec::new();
        let mut numbers = HashMap::new();
        for device in 1..=3 {
            let login = client::login(&process.url(), "ada", PASSWORD, "laptop");
            let (number, token) = login.unwrap();
            tokens.push(token);
            numbers.insert(number, device);
        }
        let mut this = Self {
            folder,
            account,
            process: Some(process),
            remotes: Vec::new(),
            tokens,
            numbers,
        };
        this.connect();
        Box::new(this)
    }

    fn connect(&mut self) {
        let url = self.process.as_ref().unwrap().url();
        let remotes = self.tokens.iter().map(|token| Remote::new(&url, token));
        self.remotes = remotes.collect();
    }
}

impl Devices for OverTheNetwork {
    fn handle(&mut self, request: &Request) -> Result<Vec<(i64, Op)>, Refusal> {
        let remote = &self.remotes[request.device as usize - 1];
        match remote.sync(request.number, request.cursor, &request.batch) {
            Err(client::Error::Refused(refusal)) => Err(refusal),
            result => {
                let entries = result.unwrap().into_iter();
                Ok(entries.map(|(by, op)| (self.numbers[&by], op)).collect())
            }
        }
    }

    fn put(&self, bytes: &[u8]) -> Hash {
        let hash = self.remotes[0].put(bytes).unwrap();
        assert_eq!(self.remotes[1].get(&hash).unwrap(), bytes);
        hash
    }

    fn chunks(&self, content: Content) -> Option<Vec<Hash>> {
        self.remotes[2].chunks(content).unwrap()
    }

    fn entries(&self) -> Vec<(i64, Op)> {
        let entries = self.remotes[0].sync(0, Cursor::START, &Vec::new());
        entries.unwrap()
    }

    fn restart(&mut self) {
        self.process = None;
        self.process = Some(Process::start(&self.folder));
        self.connect();
    }

    fn store(&self) -> &Path {
        &self.account
    }
}

macro_rules! both_ways {
    ($($test:ident)*) => {
        mod in_process {
            $(#[test] fn $test() { super::$test(super::InProcess::open); })*
        }
        mod over_the_network {
            $(#[test] fn $test() { super::$test(super::OverTheNetwork::open); })*
        }
    };
}

both_ways! {
    a_device_learns_what_happened_since_its_cursor
    a_batch_is_applied_as_a_whole_or_not_at_all
    a_device_changes_nothing_before_it_has_seen_everything
    an_overtaken_request_changes_nothing_even_after_a_restart
    a_refused_request_overtakes_too
    a_file_counts_only_when_all_its_chunks_are_verified
    a_device_that_has_seen_more_than_there_is_gets_an_error
    a_device_that_has_seen_something_else_gets_an_error
}

type Open = fn(&str) -> Box<dyn Devices>;

fn cursor_after(entries: &[(i64, Op)]) -> Cursor {
    let after = |cursor: Cursor, entry| cursor.after(entry);
    entries.iter().fold(Cursor::START, after)
}

fn request(device: i64, number: i64, cursor: Cursor, ops: &[Op]) -> Request {
    let batch = ops.iter().map(|op| (op.clone(), Vec::new())).collect();
    Request {
        device,
        number,
        cursor,
        batch,
    }
}

fn folder(id: u128, name: &str) -> Op {
    Op::Create {
        id: FileId(id),
        parent: FileId::ROOT,
        name: name.into(),
        kind: Kind::Folder,
    }
}

fn file(id: u128, name: &str, bytes: &[u8]) -> Op {
    Op::Create {
        id: FileId(id),
        parent: FileId::ROOT,
        name: name.into(),
        kind: Kind::File(content(bytes)),
    }
}

fn content(bytes: &[u8]) -> Content {
    Content(blake3::hash(bytes).into())
}

fn a_device_learns_what_happened_since_its_cursor(open: Open) {
    let mut server = open("cursor");
    let halves = [&b"some "[..], b"bytes"].map(|half| server.put(half));
    let ops = [
        folder(u128::MAX, "Fotos"),
        file(1, "Ä 📷 '\";", b"some bytes"),
        file(2, "empty", b""),
        Op::Edit {
            id: FileId(2),
            content: content(b"bytes"),
        },
        Op::Move {
            id: FileId(1),
            parent: FileId(u128::MAX),
            name: "a".into(),
        },
        Op::Delete { id: FileId(2) },
    ];
    let mut first = request(1, 1, Cursor::START, &ops[..3]);
    first.batch[1].1 = halves.to_vec();
    let by = |device, ops: &[Op]| -> Vec<_> { ops.iter().map(|op| (device, op.clone())).collect() };
    assert_eq!(server.handle(&first).unwrap(), by(1, &ops[..3]));
    let mut second = request(2, 1, cursor_after(&server.entries()[..3]), &ops[3..]);
    second.batch[0].1 = vec![halves[1]];
    assert_eq!(server.handle(&second).unwrap(), by(2, &ops[3..]));

    for number in 2..4 {
        let all = [by(1, &ops[..3]), by(2, &ops[3..])].concat();
        for seen in 0..=all.len() {
            let request = request(3, number, cursor_after(&server.entries()[..seen]), &[]);
            let entries = server.handle(&request);
            assert_eq!(entries.unwrap(), all[seen..]);
        }
        let chunks = |bytes: &[u8]| server.chunks(content(bytes));
        assert_eq!(chunks(b"some bytes"), Some(halves.to_vec()));
        assert_eq!(chunks(b""), Some(Vec::new()));
        assert_eq!(chunks(b"other bytes"), None);
        server.restart();
    }
}

/// Otherwise others would see half of two swapped names. The tree in memory must not keep the first
/// half either.
fn a_batch_is_applied_as_a_whole_or_not_at_all(open: Open) {
    let mut server = open("batch");
    let bad = request(1, 1, Cursor::START, &[folder(1, "a"), folder(2, "a")]);
    let error = server.handle(&bad).unwrap_err();
    assert!(matches!(error, Refusal::Op(engine::Error::NameTaken)));
    assert_eq!(
        server.handle(&request(2, 1, Cursor::START, &[])).unwrap(),
        []
    );

    let good = [folder(2, "a"), folder(1, "b")];
    let entries = server.handle(&request(1, 2, Cursor::START, &good)).unwrap();
    assert_eq!(entries, good.map(|op| (1, op)));
}

fn a_device_changes_nothing_before_it_has_seen_everything(open: Open) {
    let mut server = open("seen");
    let [a, b] = [[folder(1, "a")], [folder(2, "b")]];
    server.handle(&request(1, 1, Cursor::START, &a)).unwrap();
    let entries = server.handle(&request(2, 1, Cursor::START, &b)).unwrap();
    assert_eq!(entries, a.map(|op| (1, op)));
    let cursor = cursor_after(&server.entries()[..1]);
    let entries = server.handle(&request(2, 2, cursor, &b)).unwrap();
    assert_eq!(entries, b.map(|op| (2, op)));
}

/// The device gave up on the first request, and its user took the change back. A restart must not
/// make the server forget that.
fn an_overtaken_request_changes_nothing_even_after_a_restart(open: Open) {
    let mut server = open("overtaken");
    server.handle(&request(1, 2, Cursor::START, &[])).unwrap();
    for _ in 0..2 {
        for number in 1..=2 {
            let late = request(1, number, Cursor::START, &[folder(1, "a")]);
            assert_eq!(server.handle(&late).unwrap(), []);
        }
        server.restart();
    }
    // The numbers of another device have nothing to do with it.
    let entries = server.handle(&request(2, 1, Cursor::START, &[folder(1, "a")]));
    assert_eq!(entries.unwrap().len(), 1);
}

/// The device had an answer to the later request, so it gave up on the first one, whatever that answer
/// was. That chunks are missing is the usual one, and sending them takes time.
fn a_refused_request_overtakes_too(open: Open) {
    let mut server = open("refused");
    let mut missing = request(1, 2, Cursor::START, &[file(2, "b", b"some bytes")]);
    missing.batch[0].1 = vec![blake3::hash(b"some bytes")];
    let ahead = cursor_after(&[(1, folder(1, "a"))]);
    let refused = [
        missing,
        request(1, 4, Cursor::START, &[file(2, "b", b"some bytes")]),
        request(1, 6, Cursor::START, &[Op::Delete { id: FileId(2) }]),
        request(1, 8, ahead, &[]),
    ];
    for later in refused {
        server.handle(&later).unwrap_err();
        server.restart();
        let late = request(1, later.number - 1, Cursor::START, &[folder(1, "a")]);
        assert_eq!(server.handle(&late).unwrap(), [], "{}", later.number);
    }
}

fn a_file_counts_only_when_all_its_chunks_are_verified(open: Open) {
    let mut server = open("verified");
    let [first, second] = [b"some ", b"bytes"].map(|half| blake3::hash(half));
    let mut number = 0;
    let mut upload = |server: &mut dyn Devices, chunks: &[Hash]| {
        number += 1;
        let mut request = request(1, number, Cursor::START, &[file(1, "a", b"some bytes")]);
        request.batch[0].1 = chunks.to_vec();
        server.handle(&request)
    };
    let missing = |result| match result {
        Err(Refusal::Missing(chunks)) => chunks,
        _ => panic!("{result:?}"),
    };

    let both = [first, second];
    assert_eq!(missing(upload(&mut *server, &both)), both);
    server.put(b"some ");
    assert_eq!(missing(upload(&mut *server, &both)), [second]);
    server.put(b"bytes");
    let name = first.to_string();
    fs::write(server.store().join(&name[..2]).join(&name), b"same ").unwrap();
    assert_eq!(missing(upload(&mut *server, &both)), [first]);
    server.put(b"some ");

    for wrong in [&[][..], &[first], &[second, first]] {
        let result = upload(&mut *server, wrong);
        assert!(matches!(result, Err(Refusal::WrongContent)), "{result:?}");
    }
    assert_eq!(
        server.handle(&request(2, 1, Cursor::START, &[])).unwrap(),
        []
    );
    assert_eq!(server.chunks(content(b"some bytes")), None);
    assert_eq!(upload(&mut *server, &both).unwrap().len(), 1);
}

/// The server may have been restored from an old backup. An empty answer would tell the device that
/// all is well.
fn a_device_that_has_seen_more_than_there_is_gets_an_error(open: Open) {
    let mut server = open("ahead");
    let ahead = cursor_after(&[(1, folder(1, "a"))]);
    let error = server.handle(&request(1, 1, ahead, &[folder(1, "a")]));
    assert!(matches!(error, Err(Refusal::Ahead)));
    assert_eq!(
        server.handle(&request(1, 1, Cursor::START, &[])).unwrap(),
        []
    );
}

/// After that, the journal has grown again. The device would take the wrong entries for the next ones,
/// and nothing about their number is wrong.
fn a_device_that_has_seen_something_else_gets_an_error(open: Open) {
    let mut server = open("something-else");
    let others = [folder(1, "a"), folder(2, "b"), folder(3, "c")];
    server
        .handle(&request(1, 1, Cursor::START, &others))
        .unwrap();
    let mut wrong = vec![];
    // Only the first entry is another one, or only the last.
    for replaced in [0, 2] {
        let mut entries = server.entries();
        entries[replaced].1 = folder(4, "d");
        wrong.extend((replaced + 1..=3).map(|seen| cursor_after(&entries[..seen])));
    }
    wrong.push(Cursor {
        seen: -1,
        ..Cursor::START
    });
    for _ in 0..2 {
        for (number, cursor) in (1..).zip(&wrong) {
            for batch in [&[][..], &[folder(5, "e")]] {
                let result = server.handle(&request(2, number, *cursor, batch));
                assert!(
                    matches!(result, Err(Refusal::Ahead)),
                    "{cursor:?}: {result:?}"
                );
            }
        }
        server.restart();
    }
    assert_eq!(server.entries().len(), 3);
}
