//! Broken and hostile input, for the server and for the side of the device.

mod common;
#[path = "common/cursor.rs"]
mod cursor;

use std::{
    fs::File,
    io::{ErrorKind, Read, Write},
    net::{Shutdown, TcpListener, TcpStream},
    process::Command,
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

use blake3::Hash;
use client::{Error, Remote};
use common::{PASSWORD, Process, create_account, empty_folder};
use cursor::cursor_after;
use engine::{Content, FileId, Kind, Op};
use protocol::{Batch, Cursor, Token, encode};
use rustix::process::{Resource, Rlimit, getrlimit, setrlimit};

const MIB: usize = 1024 * 1024;

fn head(what: &str, token: &Token, len: usize) -> String {
    format!(
        "POST /{what} HTTP/1.1\r\nHost: cloud\r\nAuthorization: Bearer {}\r\n\
         Content-Length: {len}\r\n\r\n",
        Hash::from_bytes(*token)
    )
}

/// Leaves the answer unread.
fn send(address: &str, what: &str, token: &Token, body: &[u8]) -> TcpStream {
    let mut stream = TcpStream::connect(address).unwrap();
    let request = [head(what, token, body.len()).as_bytes(), body].concat();
    stream.write_all(&request).unwrap();
    stream
}

/// A server with one device each of ada and bob.
fn start(test: &str) -> (Process, Token, Remote) {
    start_with(Command::new("env"), test)
}

/// `command` is for [`Process::start_with`].
fn start_with(command: Command, test: &str) -> (Process, Token, Remote) {
    let folder = empty_folder(test);
    let process = Process::start_with(command, &folder, "127.0.0.1:0", &[]);
    let [ada, bob] = ["ada", "bob"].map(|name| {
        create_account(&folder, name);
        let login = client::login(&process.url(), name, PASSWORD, "laptop");
        login.unwrap().1
    });
    let bob = Remote::new(&process.url(), &bob);
    (process, ada, bob)
}

/// The most memory that the server ever had, in bytes.
fn peak(process: &Process) -> usize {
    let status = std::fs::read_to_string(format!("/proc/{}/status", process.child.id())).unwrap();
    let line = status.lines().find_map(|line| line.strip_prefix("VmHWM:"));
    let kib = line.unwrap().trim().strip_suffix(" kB").unwrap();
    kib.parse::<usize>().unwrap() * 1024
}

/// How much more memory the server needs in the next seconds, at most until it is `limit`.
fn growth(process: &Process, before: usize, limit: usize) -> usize {
    let start = Instant::now();
    loop {
        let growth = peak(process) - before;
        if growth >= limit || start.elapsed() > Duration::from_secs(3) {
            return growth;
        }
        thread::sleep(Duration::from_millis(50));
    }
}

fn folder(id: u128, name: String) -> (Op, Vec<Hash>) {
    let op = Op::Create {
        id: FileId(id),
        parent: FileId::ROOT,
        name,
        kind: Kind::Folder,
    };
    (op, Vec::new())
}

#[test]
fn strangers_cannot_fill_the_memory() {
    let folder = empty_folder("strangers");
    let process = Process::start(&folder);
    let before = peak(&process);
    let body = vec![b'a'; 19 * MIB / 10];
    let strangers = (0..100).map(|_| {
        let mut stream = TcpStream::connect(&process.address).unwrap();
        let head = "POST /login HTTP/1.1\r\nHost: cloud\r\nContent-Length: 2000000\r\n\r\n";
        // It fails if the server hangs up, which is what it should do.
        let _ = stream.write_all(&[head.as_bytes(), &body].concat());
        stream
    });
    let strangers: Vec<_> = strangers.collect();
    let growth = growth(&process, before, 64 * MIB);
    assert!(growth < 64 * MIB, "{growth} bytes");
    drop(strangers);
}

/// The server reads what they send before it refuses it, so that the next question on that connection
/// arrives. Here one byte is always missing, on more connections than there may be.
#[test]
fn strangers_who_never_finish_need_little_memory() {
    // Each connection is an open file of this process too.
    let most = getrlimit(Resource::Nofile).maximum;
    let limit = Rlimit {
        current: most,
        maximum: most,
    };
    setrlimit(Resource::Nofile, limit).unwrap();
    let (process, _, bob) = start("unfinished");
    let before = peak(&process);
    let head = head("sync", &[0; 32], 65_000);
    let request = [head.as_bytes(), &[7; 64_999]].concat();
    let strangers = (0..2_000).map(|_| {
        let mut stream = TcpStream::connect(&process.address).unwrap();
        // It fails if the server has hung up already, because others came.
        let _ = stream.write_all(&request);
        stream
    });
    let strangers: Vec<_> = strangers.collect();
    let growth = growth(&process, before, 64 * MIB);
    assert!(growth < 64 * MIB, "{growth} bytes");
    let (sender, answer) = mpsc::channel();
    thread::spawn(move || sender.send(bob.put(b"bytes").is_ok()));
    let answer = answer.recv_timeout(Duration::from_secs(10));
    assert_eq!(answer, Ok(true));
    drop(strangers);
}

/// It needs no more than it is long, in however many parts it arrives.
#[test]
fn a_login_that_comes_byte_by_byte_needs_little_memory() {
    let (process, ..) = start("byte-by-byte");
    let before = peak(&process);
    let mut stream = TcpStream::connect(&process.address).unwrap();
    stream.set_nodelay(true).unwrap();
    let head = "POST /login HTTP/1.1\r\nHost: cloud\r\nContent-Length: 8000\r\n\r\n";
    stream.write_all(head.as_bytes()).unwrap();
    for _ in 0..7_000 {
        stream.write_all(b"a").unwrap();
        // So that the server reads them one by one.
        thread::sleep(Duration::from_micros(200));
    }
    let growth = peak(&process) - before;
    assert!(growth < 8 * MIB, "{growth} bytes");
}

/// Whoever comes when too many wait is told so at once, wherever a password is asked for.
#[test]
fn few_wait_until_their_password_is_looked_at() {
    let (process, ..) = start("in-line");
    let app = "Sec-Fetch-Site: same-origin\r\nContent-Type: application/json\r\n";
    let wrong = encode(&("ada", "wrong", "stranger"));
    let json = br#"{"name":"ada","password":"wrong","device":"stranger"}"#;
    for (what, headers, body) in [("login", "", &wrong[..]), ("web/login", app, &json[..])] {
        let request = format!(
            "POST /{what} HTTP/1.1\r\nHost: cloud\r\nConnection: close\r\n{headers}\
             Content-Length: {}\r\n\r\n",
            body.len()
        );
        let request = [request.as_bytes(), body].concat();
        let strangers = (0..100).map(|_| {
            let mut stream = TcpStream::connect(&process.address).unwrap();
            stream.write_all(&request).unwrap();
            stream
        });
        let strangers: Vec<_> = strangers.collect();
        let mut busy = 0;
        for mut stream in strangers {
            let mut answer = Vec::new();
            stream.read_to_end(&mut answer).unwrap();
            let answer = String::from_utf8_lossy(&answer).to_lowercase();
            if answer.starts_with("http/1.1 503") {
                assert!(answer.contains("\r\nretry-after: 5\r\n"), "{answer}");
                busy += 1;
            }
        }
        // One has its turn and 20 wait.
        assert!((1..=79).contains(&busy), "{what}: {busy}");
        // Nobody waits any more, so there is a place again.
        client::login(&process.url(), "ada", PASSWORD, "laptop").unwrap();
    }
}

/// Only a batch can be large.
#[test]
fn the_server_does_not_read_more_than_a_question_can_have() {
    let (process, ada, bob) = start("too-large");
    for what in ["put", "get", "chunks", "deleted", "devices", "revoke"] {
        let mut stream = TcpStream::connect(&process.address).unwrap();
        let head = head(what, &ada, 1 << 40);
        stream.write_all(head.as_bytes()).unwrap();
        let sent = (0..64).take_while(|_| stream.write_all(&[7; MIB]).is_ok());
        assert!(sent.count() < 64, "{what}");
    }
    bob.put(&[7; 4 * MIB]).unwrap();
}

/// An operation can have 3 bytes and needs 128 in memory.
#[test]
fn a_batch_needs_little_more_memory_than_its_bytes() {
    let (process, ada, _) = start("many-operations");
    let before = peak(&process);
    let batch: Batch = vec![(Op::Delete { id: FileId(1) }, Vec::new()); 4 * MIB / 3];
    let body = encode(&(1i64, Cursor::START, batch));
    let mut stream = send(&process.address, "sync", &ada, &body);
    assert!(stream.read(&mut [0]).unwrap() > 0);
    let growth = peak(&process) - before;
    let times = growth / body.len();
    assert!(times < 10, "{growth} bytes, {times} times the request");
}

/// The shortest changes of which a batch can have as many as it likes.
#[test]
fn the_largest_batch_needs_little_more_memory_than_its_bytes() {
    let (process, ada, _) = start("most-operations");
    let before = peak(&process);
    let id = FileId(1 << 120);
    let batch: Batch = vec![(Op::Delete { id }, Vec::new()); 4 * MIB / 20];
    let body = encode(&(1i64, Cursor::START, batch));
    let mut stream = send(&process.address, "sync", &ada, &body);
    let mut status = [0; 12];
    stream.read_exact(&mut status).unwrap();
    // It has read all of it, and there is nothing to delete.
    assert_eq!(&status, b"HTTP/1.1 200");
    let growth = peak(&process) - before;
    let times = growth / body.len();
    assert!(times < 10, "{growth} bytes, {times} times the request");
}

#[test]
fn answers_that_nobody_reads_do_not_fill_the_memory() {
    // Otherwise glibc keeps what each thread has given back. The image has musl, which does not.
    let mut command = Command::new("env");
    command.env("MALLOC_ARENA_MAX", "1");
    let (process, ada, _) = start_with(command, "unread");
    let batch = (1..=20_000).map(|id| folder(id, format!("{id:0100}")));
    let remote = Remote::new(&process.url(), &ada);
    remote.sync(1, Cursor::START, &batch.collect()).unwrap();
    let before = peak(&process);
    let question = encode(&(2i64, Cursor::START, Batch::new()));
    let ask = |_| send(&process.address, "sync", &ada, &question);
    let unread: Vec<_> = (0..200).map(ask).collect();
    let growth = growth(&process, before, 128 * MIB);
    assert!(growth < 128 * MIB, "{growth} bytes");
    drop(unread);
}

#[test]
fn many_requests_of_one_device_do_not_hold_up_others() {
    let (process, ada, bob) = start("many-requests");
    // Small, because every thread has one in memory.
    let chunk = Remote::new(&process.url(), &ada).put(&[7; MIB / 16]);
    let op = Op::Edit {
        id: FileId(1),
        content: Content([0; 32]),
    };
    let question = encode(&(1i64, Cursor::START, vec![(op, vec![chunk.unwrap(); 8])]));
    let ask = |_| send(&process.address, "sync", &ada, &question);
    let requests: Vec<_> = (0..700).map(ask).collect();
    let start = Instant::now();
    bob.devices().unwrap();
    let waited = start.elapsed();
    assert!(waited < Duration::from_secs(2), "{waited:?}");
    drop(requests);
}

/// Answers every connection with what `answer` writes for the name of the question.
fn hostile_server(mut answer: impl FnMut(&str, TcpStream) + Send + 'static) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let mut request = Vec::new();
            let head = loop {
                let mut byte = [0];
                stream.read_exact(&mut byte).unwrap();
                request.push(byte[0]);
                if request.ends_with(b"\r\n\r\n") {
                    break String::from_utf8(request).unwrap().to_lowercase();
                }
            };
            let len = head.split("content-length: ").nth(1).unwrap();
            let len = len.lines().next().unwrap().parse().unwrap();
            stream.read_exact(&mut vec![0; len]).unwrap();
            let what = head.split([' ', '/']).nth(2).unwrap();
            answer(what, stream);
        }
    });
    url
}

#[test]
fn a_device_accepts_only_status_200_and_follows_nobody() {
    let other = TcpListener::bind("127.0.0.1:0").unwrap();
    other.set_nonblocking(true).unwrap();
    let place = format!("http://{}/revoke", other.local_addr().unwrap());
    let statuses = [201, 202, 206, 300, 301, 302, 303, 307, 308, 401, 502];
    let mut next = statuses.into_iter();
    let url = hostile_server(move |_, mut stream| {
        // The right answer to `revoke`.
        let answer = format!(
            "HTTP/1.1 {} Status\r\nLocation: {place}\r\nContent-Length: 1\r\n\
             Connection: close\r\n\r\n\0",
            next.next().unwrap()
        );
        stream.write_all(answer.as_bytes()).unwrap();
    });
    for status in statuses {
        let result = Remote::new(&url, &[7; 32]).revoke(1);
        assert!(
            matches!(result, Err(Error::Failed(_))),
            "{status} {result:?}"
        );
    }
    let visitor = other.accept().map(|_| ());
    assert_eq!(visitor.unwrap_err().kind(), ErrorKind::WouldBlock);
}

/// Only a list can be large.
#[test]
fn a_device_gives_up_on_an_endless_answer() {
    let (sender, sent) = mpsc::channel();
    let url = hostile_server(move |_, mut stream| {
        stream.write_all(b"HTTP/1.1 200 OK\r\n\r\n").unwrap();
        let written = (0..64).take_while(|_| stream.write_all(&[0; MIB]).is_ok());
        sender.send(written.count()).unwrap();
    });
    let remote = Remote::new(&url, &[7; 32]);
    let hash = blake3::hash(b"bytes");
    let ask: [(&str, &dyn Fn() -> bool); 4] = [
        ("login", &|| {
            client::login(&url, "ada", PASSWORD, "laptop").is_err()
        }),
        ("put", &|| remote.put(b"bytes").is_err()),
        ("get", &|| remote.get(&hash).is_err()),
        ("revoke", &|| remote.revoke(1).is_err()),
    ];
    for (what, failed) in ask {
        assert!(failed(), "{what}");
        assert!(sent.recv().unwrap() < 64, "{what}");
    }
}

/// A list may be long, but nobody has memory for one without an end.
#[test]
fn a_device_gives_up_on_an_endless_list() {
    let (sender, sent) = mpsc::channel();
    let entry = encode(&(1_i64, folder(1, "x".repeat(100)).0));
    let url = hostile_server(move |what, mut stream| {
        let start = match what {
            "sync" => encode(&Ok::<_, ()>(usize::MAX)),
            _ => encode(&Ok::<_, ()>(Some(usize::MAX))),
        };
        let start = [&b"HTTP/1.1 200 OK\r\n\r\n"[..], &start].concat();
        stream.write_all(&start).unwrap();
        let entries = entry.repeat(MIB / entry.len());
        let written = (0..512).take_while(|_| stream.write_all(&entries).is_ok());
        sender.send(written.count()).unwrap();
    });
    let remote = Remote::new(&url, &[7; 32]);
    // Of a journal it takes the first piece, and asks for the next one.
    let entries = remote.sync(1, Cursor::START, &Batch::new()).unwrap();
    assert!(entries.len() > 100_000, "{}", entries.len());
    assert!(sent.recv().unwrap() < 128);
    assert!(remote.chunks(Content([7; 32])).is_err());
    assert!(sent.recv().unwrap() < 256);
}

/// They grow with the number of files, or of devices. If there were a limit, a device beyond it could
/// never sync again.
#[test]
fn lists_can_be_larger_than_everything_else() {
    let (process, ada, _) = start("lists");
    let remote = Remote::new(&process.url(), &ada);
    let batch: Batch = (1..=60_000)
        .map(|id| folder(id, format!("{id:0100}")))
        .collect();
    assert!(encode(&batch).len() > protocol::LIMIT);
    let entries = remote.sync(1, Cursor::START, &batch).unwrap();
    assert!(
        entries
            .iter()
            .map(|(_, op)| op)
            .eq(batch.iter().map(|(op, _)| op))
    );

    let hashes = vec![blake3::hash(b"bytes"); 200_000];
    let devices = vec![(1i64, "a name of 32 bytes, or a bit more".to_owned()); 200_000];
    let (chunks, all) = (hashes.clone(), devices.clone());
    let url = hostile_server(move |what, mut stream| {
        let body = match what {
            "chunks" => encode(&Ok::<_, ()>(Some(&chunks))),
            _ => encode(&Ok::<_, ()>(&all)),
        };
        assert!(body.len() > protocol::LIMIT);
        let head = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", body.len());
        stream
            .write_all(&[head.as_bytes(), &body].concat())
            .unwrap();
    });
    let remote = Remote::new(&url, &[7; 32]);
    assert!(remote.chunks(Content([7; 32])).unwrap() == Some(hashes));
    assert!(remote.devices().unwrap() == devices);
}

/// Each of them would take one of the connections that the system allows.
#[test]
fn strangers_who_take_for_ever_are_sent_away() {
    let folder = empty_folder("slow-strangers");
    let process = Process::start(&folder);
    let start = Instant::now();
    let mut strangers = ["login", "get"].map(|what| {
        let mut stream = TcpStream::connect(&process.address).unwrap();
        let head = head(what, &[7; 32], 1000);
        stream.write_all(head.as_bytes()).unwrap();
        let timeout = Some(Duration::from_secs(1));
        stream.set_read_timeout(timeout).unwrap();
        stream
    });
    for stream in &mut strangers {
        // Still something every second.
        while stream
            .read(&mut [0])
            .is_err_and(|e| e.kind() == ErrorKind::WouldBlock)
        {
            assert!(start.elapsed() < Duration::from_secs(60));
            let _ = stream.write_all(&[7]);
        }
    }
}

/// A limit for each read would never end this.
#[test]
fn a_device_gives_up_on_a_server_that_never_agrees_on_a_key() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("https://{}", listener.local_addr().unwrap());
    thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        // The start of a long message of the handshake.
        stream.write_all(&[22, 3, 3, 0x40, 0]).unwrap();
        while stream.write_all(&[2]).is_ok() {
            thread::sleep(Duration::from_millis(300));
        }
    });
    let (sender, result) = mpsc::channel();
    thread::spawn(move || sender.send(Remote::new(&url, &[7; 32]).revoke(1)));
    let result = result.recv_timeout(Duration::from_secs(50));
    let result = result.expect("the device gives up");
    assert!(matches!(result, Err(Error::Failed(_))), "{result:?}");
}

/// The end of its question arrives later than the beginning, as over a real line. If the server hung
/// up in between, the device would see a broken connection when it asks the next one.
#[test]
fn a_device_that_is_denied_can_ask_again() {
    let folder = empty_folder("ask-again");
    let process = Process::start(&folder);
    let mut stream = TcpStream::connect(&process.address).unwrap();
    let timeout = Some(Duration::from_secs(60));
    stream.set_read_timeout(timeout).unwrap();
    let denied = encode(&Err::<(), _>(protocol::Refusal::Denied));
    for _ in 0..3 {
        let head = head("get", &[7; 32], 32);
        stream.write_all(head.as_bytes()).unwrap();
        thread::sleep(Duration::from_millis(100));
        stream.write_all(&[7; 32]).unwrap();
        let mut answer = Vec::new();
        while !answer.ends_with(&[b"\r\n\r\n", &denied[..]].concat()) {
            let mut byte = [0];
            stream.read_exact(&mut byte).unwrap();
            answer.push(byte[0]);
        }
    }
}

/// The server does not wait for a large question, so it has to hang up. Without a word about it, the
/// device could ask the next one just before, and would get no answer.
#[test]
fn a_device_that_is_denied_learns_that_the_connection_ends() {
    let process = Process::start(&empty_folder("denied-large"));
    let mut stream = TcpStream::connect(&process.address).unwrap();
    let head = head("put", &[7; 32], 100_000);
    stream.write_all(head.as_bytes()).unwrap();
    let mut answer = String::new();
    stream.read_to_string(&mut answer).unwrap();
    let answer = answer.to_lowercase();
    assert!(answer.contains("\r\nconnection: close\r\n"), "{answer:?}");
}

/// A thief could keep all connections for ever otherwise, and what has arrived in memory. But a device
/// with a slow line may take as long as it needs.
#[test]
fn a_device_that_is_revoked_learns_that_nobody_waits_for_its_question() {
    let folder = empty_folder("revoked-slow");
    create_account(&folder, "ada");
    let process = Process::start(&folder);
    let [(_, phone), (stolen, laptop)] = ["phone", "laptop"]
        .map(|device| client::login(&process.url(), "ada", PASSWORD, device).unwrap());
    let body = encode(&[7u8; 40].to_vec());
    let [mut slow, mut thief] = [(phone, body.len()), (laptop, 1000)].map(|(token, len)| {
        let mut stream = TcpStream::connect(&process.address).unwrap();
        let head = head("put", &token, len);
        stream.write_all(head.as_bytes()).unwrap();
        stream
    });
    // Until the server has seen both tokens.
    thread::sleep(Duration::from_secs(1));
    let remote = Remote::new(&process.url(), &phone);
    remote.sign_out(PASSWORD, Some(stolen)).unwrap();
    for byte in body {
        slow.write_all(&[byte]).unwrap();
        // It fails if the server hangs up, which is what it should do.
        let _ = thief.write_all(&[7]);
        thread::sleep(Duration::from_secs(1));
    }
    let mut answer = [0; 12];
    slow.read_exact(&mut answer).unwrap();
    assert_eq!(&answer, b"HTTP/1.1 200");
    let timeout = Some(Duration::from_secs(1));
    thief.set_read_timeout(timeout).unwrap();
    let answer = thief.read(&mut [0]);
    let is_open = answer.is_err_and(|error| error.kind() == ErrorKind::WouldBlock);
    assert!(!is_open, "the server still listens");
}

/// Random numbers, and what they are made to: requests and answers that are almost right.
struct Random(oorandom::Rand64);

impl Random {
    fn below(&mut self, end: usize) -> usize {
        self.0.rand_range(0..end as u64) as usize
    }

    fn one_in(&mut self, count: usize) -> bool {
        self.below(count) == 0
    }

    fn any<T: Clone>(&mut self, values: &[T]) -> T {
        values[self.below(values.len())].clone()
    }

    fn damage(&mut self, bytes: &mut Vec<u8>) {
        for _ in 0..=self.below(3) {
            let at = self.below(bytes.len() + 1);
            let end = (at + self.below(3)).min(bytes.len());
            match self.below(6) {
                0 => bytes.truncate(at),
                1 => bytes[at..end]
                    .iter_mut()
                    .for_each(|b| *b ^= 1 << self.below(8)),
                2 => bytes[at..end].fill(self.below(256) as u8),
                // As a length, it is the highest one there is.
                3 => {
                    let highest = [&[0xff; 9][..], &[1]].concat();
                    bytes.splice(at..end, highest);
                }
                4 => {
                    let more: Vec<_> = (0..self.below(20)).map(|_| self.below(256) as u8).collect();
                    bytes.splice(at..at, more);
                }
                _ => bytes.extend_from_within(at..),
            }
        }
    }

    /// `files` are contents and their chunks, not all of them right.
    fn batch(&mut self, files: &[(Content, Vec<Hash>)]) -> Batch {
        let ops = 0..self.any(&[1, 1, 1, 2, 3]);
        ops.map(|_| {
            let id = FileId(self.below(8) as u128);
            let parent = match self.below(3) {
                0 => FileId(self.below(8) as u128),
                _ => FileId::ROOT,
            };
            let long = "long".repeat(20_000);
            let name = match self.below(8) {
                0 => self.any(&["", ".", "..", "/", "a/b", "\0", &long]).into(),
                _ => self.below(20).to_string(),
            };
            let (content, chunks) = self.any(files);
            let op = match self.below(5) {
                0 => Op::Create {
                    id,
                    parent,
                    name,
                    kind: Kind::Folder,
                },
                1 => Op::Create {
                    id,
                    parent,
                    name,
                    kind: Kind::File(content),
                },
                2 => Op::Edit { id, content },
                3 => Op::Move { id, parent, name },
                _ => Op::Delete { id },
            };
            (op, chunks)
        })
        .collect()
    }

    /// A request whose head is wrong, or does not fit to the body.
    fn strange(&mut self, what: &str, token: &Token, body: &[u8]) -> Vec<u8> {
        let head = head(what, token, body.len());
        let length = format!("Content-Length: {}", body.len());
        let authorization = head.lines().nth(2).unwrap().to_string();
        let mut head = match self.below(10) {
            0 => {
                let methods = ["GET", "PUT", "HEAD", "OPTIONS", "CONNECT", "post", ""];
                head.replacen("POST", self.any(&methods), 1)
            }
            1 => {
                let long = "/long".repeat(20_000);
                let paths = [
                    "", "/", "/sync/", "//sync", "/%73ync", "/../sync", "*", &long,
                ];
                head.replacen(&format!("/{what}"), self.any(&paths), 1)
            }
            2 => head.replacen(&length, "X: x", 1),
            3 => {
                let lengths = [
                    "0",
                    "1",
                    "-1",
                    "99999999",
                    "99999999999999999999",
                    "",
                    "1, 2",
                ];
                let other = format!("Content-Length: {}", self.any(&lengths));
                let other = match self.below(2) {
                    0 => other,
                    _ => format!("{length}\r\n{other}"),
                };
                head.replacen(&length, &other, 1)
            }
            4 => {
                let others = ["X: x", "Authorization: Bearer ", "Authorization: \u{ff}"];
                head.replacen(&authorization, self.any(&others), 1)
            }
            5 => head.replacen(&length, &format!("{authorization}\r\n{length}"), 1),
            6 => head.replacen(&length, &format!("X: {}\r\n{length}", "x".repeat(MIB)), 1),
            7 => head.replacen(&length, &format!("{}{length}", "X: x\r\n".repeat(200)), 1),
            8 => {
                let sizes = ["1", "ffffffffffffffff", "10000000000000000", "-1", "x", "0"];
                let chunked = format!("Transfer-Encoding: chunked\r\n\r\n{}", self.any(&sizes));
                head.replacen(&format!("{length}\r\n\r\n"), &format!("{chunked}\r\n"), 1)
            }
            _ => head,
        }
        .into_bytes();
        head.extend(body);
        if self.one_in(2) {
            self.damage(&mut head);
        }
        head
    }
}

/// The status and the body, or nothing if there is no whole answer.
fn answer(stream: &mut TcpStream) -> Option<(u16, Vec<u8>)> {
    let timeout = Some(Duration::from_secs(60));
    stream.set_read_timeout(timeout).unwrap();
    let mut answer = Vec::new();
    if let Err(error) = stream.read_to_end(&mut answer) {
        assert_eq!(error.kind(), ErrorKind::ConnectionReset);
    }
    let status = std::str::from_utf8(answer.get(9..12)?).unwrap();
    let status = status.parse().unwrap();
    let end = answer.windows(4).position(|bytes| bytes == b"\r\n\r\n")? + 4;
    let body = answer.split_off(end);
    let head = answer.to_ascii_lowercase();
    let head = String::from_utf8(head).unwrap();
    let body = match head.contains("\r\ntransfer-encoding: chunked\r\n") {
        true => joined(&body)?,
        false => body,
    };
    Some((status, body))
}

/// What is in a body that came in parts. `None` if the end is missing.
fn joined(mut body: &[u8]) -> Option<Vec<u8>> {
    let mut parts = Vec::new();
    loop {
        let end = body.windows(2).position(|bytes| bytes == b"\r\n")?;
        let len = std::str::from_utf8(&body[..end]).unwrap();
        let len = usize::from_str_radix(len, 16).unwrap();
        if len == 0 {
            return Some(parts);
        }
        body = &body[end + 2..];
        parts.extend(body.get(..len)?);
        body = body.get(len + 2..)?;
    }
}

fn understood<T: serde::de::DeserializeOwned>(body: &[u8]) -> bool {
    protocol::decode::<Result<T, protocol::Refusal>>(body).is_ok()
}

/// `FUZZ_SEED` chooses what happens, `FUZZ_SECONDS` for how long.
fn fuzz() -> (Random, impl Fn() -> bool) {
    let get = |name| std::env::var(name).ok().map(|value| value.parse().unwrap());
    let now = std::time::UNIX_EPOCH.elapsed().unwrap().as_nanos() as u64;
    let seed: u64 = get("FUZZ_SEED").unwrap_or(now);
    let seconds = Duration::from_secs(get("FUZZ_SECONDS").unwrap_or(5));
    println!("again: FUZZ_SEED={seed} cargo test -p server --test hostile");
    let start = Instant::now();
    let random = Random(oorandom::Rand64::new(seed.into()));
    (random, move || start.elapsed() < seconds)
}

/// The server answers every request that is complete, and never says that something is wrong with
/// itself. Afterwards its journal has only what it told the devices, and others notice nothing.
#[test]
fn damaged_requests_do_no_harm() {
    let (mut random, goes_on) = fuzz();
    let folder = empty_folder("fuzz");
    create_account(&folder, "ada");
    create_account(&folder, "bob");
    let log = folder.join("log");
    let start = || {
        let mut command = Command::new("env");
        command.stderr(File::create(&log).unwrap());
        Process::start_with(command, &folder, "127.0.0.1:0", &[])
    };
    let process = start();
    let url = process.url();
    // What is damaged can have a very high number, and then the server ignores the later ones. So
    // the second device sends only damaged batches, with the right number.
    let [(_, first), (_, second), (_, bob)] =
        ["ada", "ada", "bob"].map(|name| client::login(&url, name, PASSWORD, "laptop").unwrap());
    let remote = Remote::new(&url, &second);
    let other = Remote::new(&url, &bob);

    let [one, two] = [&b"one"[..], b"two"].map(|bytes| remote.put(bytes).unwrap());
    let content = |bytes: &[u8]| Content(blake3::hash(bytes).into());
    let files = [
        (content(b"one"), vec![one]),
        (content(b"onetwo"), vec![one, two]),
        (content(b""), vec![]),
        (content(b"onetwo"), vec![two, one]),
        (content(b"three"), vec![blake3::hash(b"three")]),
    ];
    let create = |id, parent, kind| Op::Create {
        id: FileId(id),
        parent: FileId(parent),
        name: id.to_string(),
        kind,
    };
    // So that there is something to change.
    let batch = vec![
        (create(1, 0, Kind::Folder), vec![]),
        (create(2, 1, Kind::Folder), vec![]),
        (create(3, 0, Kind::File(files[0].0)), files[0].1.clone()),
        (create(4, 2, Kind::File(files[1].0)), files[1].1.clone()),
    ];
    let mut entries = remote.sync(1, Cursor::START, &batch).unwrap();
    assert_eq!(entries.len(), 4);
    let mut cursor = cursor_after(Cursor::START, &entries);
    let (mut requests, mut understood_ones, mut number) = (0, 0, 1);
    let before = peak(&process);
    while goes_on() {
        requests += 1;
        number += 1;
        let batch = random.batch(&files);
        let whats = [
            "sync", "sync", "sync", "put", "get", "chunks", "devices", "revoke",
        ];
        let mut what = random.any(&whats);
        // Every one that is understood costs the time of a password.
        if random.one_in(200) {
            what = "login";
        }
        let mut body = match what {
            "sync" => encode(&batch),
            "put" => encode(&b"one".to_vec()),
            "get" => encode(&random.any(&[one, two, blake3::hash(b"three")])),
            "chunks" => encode(&random.any(&files).0),
            "devices" => encode(&()),
            // There is no such device.
            "revoke" => encode(&1i64),
            _ => encode(&("ada", "password", "laptop")),
        };
        let mut token = first;
        if what == "sync" {
            let start = encode(&(number, cursor));
            if random.one_in(2) {
                token = second;
                if random.one_in(2) {
                    random.damage(&mut body);
                }
                body.splice(0..0, start);
            } else {
                body.splice(0..0, start);
                random.damage(&mut body);
            }
        } else if !random.one_in(5) {
            random.damage(&mut body);
        }

        let mut stream = TcpStream::connect(&process.address).unwrap();
        if random.one_in(3) {
            // Whether the server waits for more, nobody can say, so this says that there is none.
            let request = random.strange(what, &first, &body);
            let _ = stream.write_all(&request);
            let _ = stream.shutdown(Shutdown::Write);
            if let Some((status, _)) = answer(&mut stream) {
                assert!(status < 500, "{status} {}", request.escape_ascii());
            }
        } else {
            let head = head(what, &token, body.len());
            let head = head.replacen("\r\n", "\r\nConnection: close\r\n", 1);
            stream
                .write_all(&[head.as_bytes(), &body].concat())
                .unwrap();
            // Some do not wait for the answer.
            if !random.one_in(10) {
                let (status, answer) = answer(&mut stream).expect("an answer");
                let fits = match (status, what) {
                    (400, _) => true,
                    (200, "sync") => understood::<Vec<(i64, Op)>>(&answer),
                    (200, "put") => understood::<Hash>(&answer),
                    (200, "get") => understood::<Vec<u8>>(&answer),
                    (200, "chunks") => understood::<Option<Vec<Hash>>>(&answer),
                    (200, "devices") => understood::<Vec<(i64, String)>>(&answer),
                    (200, "revoke") => understood::<()>(&answer),
                    (200, _) => understood::<(i64, Token)>(&answer),
                    _ => false,
                };
                assert!(fits, "{status} {what} {}", body.escape_ascii());
                if token == second && status == 200 {
                    let new = protocol::decode::<Result<Vec<_>, protocol::Refusal>>(&answer);
                    let new = new.unwrap().unwrap_or_default();
                    cursor = cursor_after(cursor, &new);
                    entries.extend(new);
                }
                understood_ones += usize::from(status == 200);
            }
        }
        if requests % 20 == 0 {
            let start = Instant::now();
            let bytes = requests.to_string();
            let hash = other.put(bytes.as_bytes()).unwrap();
            assert_eq!(other.get(&hash).unwrap(), bytes.as_bytes());
            assert!(start.elapsed() < Duration::from_secs(10));
        }
    }
    let growth = peak(&process) - before;
    println!(
        "{requests} requests, {understood_ones} understood, {} entries, {} MiB more memory",
        entries.len(),
        growth / MIB
    );
    assert!(growth < 128 * MIB, "{growth} bytes");

    // A request that nobody waited for may still be under way.
    entries.extend(remote.sync(number + 1, cursor, &Vec::new()).unwrap());
    let said = std::fs::read_to_string(&log).unwrap();
    // The damage can be in the name too.
    let sign_ins = ["signed in: ", "wrong password: ", "no such account with "];
    let is_sign_in = |line: &&str| sign_ins.iter().any(|start| line.starts_with(start));
    let errors: Vec<_> = said.lines().filter(|line| !is_sign_in(line)).collect();
    assert_eq!(errors, [""; 0]);
    drop(process);
    let process = start();
    let remote = Remote::new(&process.url(), &second);
    assert_eq!(
        remote.sync(number + 2, Cursor::START, &Vec::new()).unwrap(),
        entries
    );
    let mut tree = engine::Tree::default();
    for (_, op) in &entries {
        tree.apply(op).unwrap();
        if let Some(content) = op.content() {
            let chunks = remote.chunks(content).unwrap().unwrap();
            let bytes = chunks.iter().map(|hash| remote.get(hash).unwrap());
            let bytes = bytes.collect::<Vec<_>>().concat();
            assert_eq!(Content(blake3::hash(&bytes).into()), content);
        }
    }
}

/// A device never takes wrong bytes for a chunk, and never panics.
#[test]
fn damaged_answers_do_no_harm() {
    let (mut random, goes_on) = fuzz();
    let bytes = b"bytes";
    let hash = blake3::hash(bytes);
    let entries: Vec<_> = (1..4)
        .map(|id| (1i64, folder(id, id.to_string()).0))
        .collect();
    let url = hostile_server(move |what, mut stream| {
        let mut body = match what {
            "get" => encode(&Ok::<_, ()>(bytes.to_vec())),
            "put" => encode(&Ok::<_, ()>(hash)),
            _ => encode(&Ok::<_, ()>(&entries)),
        };
        let raw = random.one_in(2);
        if !raw {
            random.damage(&mut body);
        }
        let head = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", body.len());
        let mut answer = [head.as_bytes(), &body].concat();
        if raw {
            random.damage(&mut answer);
        }
        let _ = stream.write_all(&answer);
    });
    let remote = Remote::new(&url, &[7; 32]);
    let (mut asked, mut accepted) = (0, 0);
    while goes_on() {
        asked += 1;
        if let Ok(right) = remote.get(&hash) {
            assert_eq!(right, bytes);
            accepted += 1;
        }
        if let Ok(right) = remote.put(bytes) {
            assert_eq!(right, hash);
        }
        let _ = remote.sync(1, Cursor::START, &Vec::new());
    }
    println!("{asked} times each question, {accepted} right chunks");
}
