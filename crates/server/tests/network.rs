mod common;
#[path = "common/cursor.rs"]
mod cursor;

use std::{
    env,
    ffi::OsStr,
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::{Shutdown, TcpListener, TcpStream},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

use blake3::{Hash, Hasher};
use client::{Error, Remote};
use common::{PASSWORD, Process, create_account, empty_folder};
use cursor::cursor_after;
use engine::{Content, FileId, Kind, Op};
use protocol::{Cursor, Refusal};
use rcgen::{CertifiedKey, KeyPair, generate_simple_self_signed};
use rusqlite::Connection;
use server::Accounts;
use tokio::{io::copy_bidirectional, net, runtime::Runtime};
use tokio_rustls::{
    TlsAcceptor,
    rustls::{ServerConfig, crypto::aws_lc_rs, pki_types::PrivateKeyDer},
};

fn is_denied<T>(result: Result<T, Error>) -> bool {
    matches!(result, Err(Error::Refused(Refusal::Denied)))
}

/// Only the beginning of a request, as over a slow line. The server says when it wants the body.
fn start_sending(address: &str, token: &str, sent: &[u8], len: usize) -> TcpStream {
    let mut stream = TcpStream::connect(address).unwrap();
    let head = format!(
        "POST /put HTTP/1.1\r\nHost: {address}\r\nAuthorization: Bearer {token}\r\n\
         Content-Length: {len}\r\nExpect: 100-continue\r\n\r\n"
    );
    stream.write_all(head.as_bytes()).unwrap();
    stream.write_all(sent).unwrap();
    stream
}

/// First its bytes are on the way, then the server reads all of them again to verify them. Both can
/// take minutes, also for the other devices of the same account.
#[test]
fn others_get_answers_while_one_sends_a_large_file() {
    let folder = empty_folder("large");
    create_account(&folder, "ada");
    create_account(&folder, "bob");
    let process = Process::start(&folder);
    let url = process.url();
    let [(_, token), (_, same), (_, other)] =
        ["ada", "ada", "bob"].map(|name| client::login(&url, name, PASSWORD, "laptop").unwrap());

    let chunk = vec![7; 4 * 1024 * 1024];
    let hex = Hash::from_bytes(token).to_string();
    let half = start_sending(&process.address, &hex, &chunk[..1024 * 1024], chunk.len());

    let sender = Remote::new(&url, &token);
    // An optimized build verifies 32 chunks too fast to tell who waits for whom.
    let mut hasher = Hasher::new();
    let mut len = 0;
    let start = Instant::now();
    while len < 32 || start.elapsed() < Duration::from_secs(1) {
        hasher.update(&chunk);
        len += 1;
    }
    let chunks = vec![sender.put(&chunk).unwrap(); len];
    let content = Content(hasher.finalize().into());
    let op = Op::Create {
        id: FileId(1),
        parent: FileId::ROOT,
        name: "large".into(),
        kind: Kind::File(content),
    };
    let start = Instant::now();
    let sending = thread::spawn(move || {
        let entries = sender.sync(1, Cursor::START, &vec![(op, chunks)]).unwrap();
        assert_eq!(entries.len(), 1);
        start.elapsed()
    });
    let others = [same, other].map(|token| Remote::new(&url, &token));
    let mut longest = Duration::ZERO;
    let mut number = 0;
    while !sending.is_finished() {
        number += 1;
        for other in &others {
            let start = Instant::now();
            other.sync(number, Cursor::START, &Vec::new()).unwrap();
            longest = longest.max(start.elapsed());
        }
    }
    let whole = sending.join().unwrap();
    assert!(longest < whole / 4, "waited {longest:?} of {whole:?}");
    drop(half);
}

/// Verifying a large file takes longer than it takes another device to send a small one. A server that
/// refuses the large one because of that, each time after reading all of it again, never gets it.
#[test]
#[ignore = "the journal is not locked while a file is verified, so the device has never seen all of it"]
fn a_large_file_is_accepted_while_another_device_sends_small_ones() {
    let folder = empty_folder("starved");
    create_account(&folder, "ada");
    let process = Process::start(&folder);
    let url = process.url();
    let [(large, token), (_, other)] =
        ["laptop", "phone"].map(|device| client::login(&url, "ada", PASSWORD, device).unwrap());
    let [sender, other] = [token, other].map(|token| Remote::new(&url, &token));

    let chunk = vec![7; 4 * 1024 * 1024];
    let chunks = vec![sender.put(&chunk).unwrap(); 32];
    let content = Content(blake3::hash(&chunk.repeat(chunks.len())).into());
    let op = Op::Create {
        id: FileId(1),
        parent: FileId::ROOT,
        name: "large".into(),
        kind: Kind::File(content),
    };
    let batch = vec![(op, chunks)];
    let is_done = AtomicBool::new(false);
    let accepted = thread::scope(|scope| {
        scope.spawn(|| {
            let mut cursor = Cursor::START;
            for number in 1.. {
                if is_done.load(Ordering::Relaxed) {
                    break;
                }
                let op = Op::Create {
                    id: FileId(1 + number as u128),
                    parent: FileId::ROOT,
                    name: format!("small {number}"),
                    kind: Kind::Folder,
                };
                let entries = other.sync(number, cursor, &vec![(op, Vec::new())]).unwrap();
                cursor = cursor_after(cursor, &entries);
                thread::sleep(Duration::from_millis(50));
            }
        });
        let mut cursor = Cursor::START;
        let accepted = (1..=5).find(|&number| {
            let entries = sender.sync(number, cursor, &batch).unwrap();
            cursor = cursor_after(cursor, &entries);
            entries.iter().any(|(by, _)| *by == large)
        });
        is_done.store(true, Ordering::Relaxed);
        accepted
    });
    assert!(accepted.is_some(), "refused 5 times");
}

#[test]
fn only_a_device_that_is_logged_in_gets_an_answer() {
    let folder = empty_folder("denied");
    create_account(&folder, "ada");
    let process = Process::start(&folder);
    let url = process.url();
    assert!(is_denied(client::login(&url, "ada", "password", "laptop")));
    assert!(is_denied(client::login(&url, "bob", PASSWORD, "laptop")));
    let [(_, phone), (stolen, token)] =
        ["phone", "laptop"].map(|device| client::login(&url, "ada", PASSWORD, device).unwrap());
    let laptop = Remote::new(&url, &token);
    let hash = laptop.put(b"bytes").unwrap();

    let phone = Remote::new(&url, &phone);
    let names = |devices: Vec<(i64, String)>| devices.into_iter().map(|(_, name)| name);
    assert!(names(phone.devices().unwrap()).eq(["laptop", "phone"]));
    phone.sign_out(PASSWORD, Some(stolen)).unwrap();
    assert!(names(phone.devices().unwrap()).eq(["phone"]));

    for denied in [laptop, Remote::new(&url, &[0; 32])] {
        // The server hangs up in the middle of this, so the device learns the reason only when it
        // asks again.
        denied.put(&vec![0; 4 * 1024 * 1024]).unwrap_err();
        assert!(is_denied(denied.sync(1, Cursor::START, &Vec::new())));
        assert!(is_denied(denied.put(b"bytes")));
        assert!(is_denied(denied.get(&hash)));
        assert!(is_denied(denied.chunks(Content(hash.into()))));
        assert!(is_denied(denied.devices()));
        assert!(is_denied(denied.revoke(stolen)));
    }
    assert_eq!(phone.get(&hash).unwrap(), b"bytes");
}

/// The rest of its bytes arrives after that, so the token was still good when the server looked at it
/// first.
#[test]
fn what_a_device_was_still_sending_when_it_was_revoked_is_denied() {
    let folder = empty_folder("still-sending");
    create_account(&folder, "ada");
    let process = Process::start(&folder);
    let url = process.url();
    let [(_, phone), (stolen, token)] =
        ["phone", "laptop"].map(|device| client::login(&url, "ada", PASSWORD, device).unwrap());
    let phone = Remote::new(&url, &phone);

    let body = protocol::encode(&b"bytes".to_vec());
    let token = Hash::from_bytes(token).to_string();
    let mut stream = start_sending(&process.address, &token, b"", body.len());
    let mut wants_body = [0; b"HTTP/1.1 100 Continue\r\n\r\n".len()];
    stream.read_exact(&mut wants_body).unwrap();
    assert!(wants_body.starts_with(b"HTTP/1.1 100 "));
    phone.sign_out(PASSWORD, Some(stolen)).unwrap();
    stream.write_all(&body).unwrap();
    let timeout = Some(Duration::from_secs(60));
    stream.set_read_timeout(timeout).unwrap();
    let denied = protocol::encode(&Err::<(), _>(Refusal::Denied));
    let mut answer = Vec::new();
    while !answer.ends_with(&denied) {
        let mut part = [0; 4096];
        let len = stream.read(&mut part).unwrap();
        assert!(len > 0, "{answer:?}");
        answer.extend(&part[..len]);
    }
    phone.get(&blake3::hash(b"bytes")).unwrap_err();
}

/// Verifying a file can take minutes, so a thief could have many requests under way that are answered
/// long after that.
#[test]
fn a_revoked_device_does_not_learn_what_happens_later() {
    let folder = empty_folder("later");
    create_account(&folder, "ada");
    let process = Process::start(&folder);
    let url = process.url();
    let [(_, phone), (stolen, token)] =
        ["phone", "laptop"].map(|device| client::login(&url, "ada", PASSWORD, device).unwrap());
    let [phone, laptop] = [phone, token].map(|token| Remote::new(&url, &token));

    let chunk = vec![7; 4 * 1024 * 1024];
    let hash = laptop.put(&chunk).unwrap();
    let file = |id, count| {
        let op = Op::Create {
            id: FileId(id),
            parent: FileId::ROOT,
            name: id.to_string(),
            kind: Kind::File(Content(blake3::hash(&chunk.repeat(count)).into())),
        };
        vec![(op, vec![hash; count])]
    };
    // A quarter of the large file shows when the server is in the middle of it.
    let [quarter, large] = [file(1, 8), file(2, 32)];
    let start = Instant::now();
    let entries = laptop.sync(1, Cursor::START, &quarter).unwrap();
    let time = start.elapsed();
    let cursor = cursor_after(Cursor::START, &entries);
    let same = laptop.clone();
    let sending = thread::spawn(move || laptop.sync(2, cursor, &large));
    thread::sleep(time);
    // Not with the password: that takes a while, and the file could be done before.
    same.revoke(stolen).unwrap();
    let secret = Op::Create {
        id: FileId(3),
        parent: FileId::ROOT,
        name: "secret".into(),
        kind: Kind::Folder,
    };
    let entries = phone.sync(1, cursor, &vec![(secret, Vec::new())]).unwrap();
    assert_eq!(entries.len(), 1);
    let answer = sending.join().unwrap();
    assert!(is_denied(answer));
}

/// Each needs 19 MiB, and whoever asks may hang up and ask again without waiting.
#[test]
#[cfg(target_os = "linux")]
fn many_logins_at_once_need_little_memory() {
    let folder = empty_folder("logins");
    create_account(&folder, "ada");
    let process = Process::start(&folder);
    let body = protocol::encode(&("ada", "wrong", "laptop"));
    for _ in 0..24 {
        let mut stream = TcpStream::connect(&process.address).unwrap();
        let head = format!(
            "POST /login HTTP/1.1\r\nHost: {}\r\nContent-Length: {}\r\n\r\n",
            process.address,
            body.len()
        );
        stream
            .write_all(&[head.as_bytes(), &body].concat())
            .unwrap();
        thread::sleep(Duration::from_millis(20));
    }
    client::login(&process.url(), "ada", PASSWORD, "laptop").unwrap();
    let status = fs::read_to_string(format!("/proc/{}/status", process.child.id())).unwrap();
    let highest = status.lines().find_map(|line| line.strip_prefix("VmHWM:"));
    let kib: u32 = highest
        .unwrap()
        .trim()
        .trim_end_matches(" kB")
        .parse()
        .unwrap();
    assert!(kib < 200 * 1024, "{kib} KiB");
}

/// The one who runs the server adds accounts while others use it. Whoever takes a name again must not
/// change the password of the first one.
#[test]
fn an_account_can_be_created_while_the_server_runs_but_only_once() {
    let folder = empty_folder("created-later");
    let process = Process::start(&folder);
    assert!(is_denied(client::login(
        &process.url(),
        "ada",
        PASSWORD,
        "laptop"
    )));
    create_account(&folder, "ada");
    let accounts = Accounts::open(&folder).unwrap();
    accounts.create("ada", "other password").unwrap_err();
    let login = |password| client::login(&process.url(), "ada", password, "laptop");
    assert!(is_denied(login("other password")));
    let (_, token) = login(PASSWORD).unwrap();
    assert_eq!(
        Remote::new(&process.url(), &token).devices().unwrap().len(),
        1
    );
    let entries = fs::read_dir(&folder).unwrap();
    assert_eq!(
        entries
            .filter(|entry| entry.as_ref().unwrap().path().is_dir())
            .count(),
        1
    );
}

/// Everyone can ask for a login, so unlike the others this request has a limit.
#[test]
fn a_stranger_cannot_send_a_large_login() {
    let process = Process::start(&empty_folder("large-login"));
    let result = client::login(&process.url(), "ada", &"a".repeat(3 << 20), "laptop");
    assert!(matches!(result, Err(Error::Failed(_))), "{result:?}");
}

/// If the server did not read what was sent, and hung up without a word, the next request could come just
/// before that and get no answer.
#[test]
fn a_denied_device_learns_the_reason_every_time() {
    let process = Process::start(&empty_folder("denied-again"));
    let stranger = Remote::new(&process.url(), &[0; 32]);
    for number in 0..2000 {
        let result = stranger.revoke(1);
        assert!(
            matches!(result, Err(Error::Refused(Refusal::Denied))),
            "{number} {result:?}"
        );
    }
}

/// Otherwise anybody could fill the memory of the server.
#[test]
fn a_stranger_is_denied_before_the_server_reads_what_they_send() {
    let folder = empty_folder("stranger");
    let process = Process::start(&folder);
    for token in ["", "no hash", &"0".repeat(64)] {
        let mut stream = start_sending(&process.address, token, b"", 1 << 40);
        let timeout = Some(Duration::from_secs(60));
        stream.set_read_timeout(timeout).unwrap();
        let mut answer = Vec::new();
        stream.read_to_end(&mut answer).unwrap();
        let denied = protocol::encode(&Err::<(), _>(Refusal::Denied));
        assert!(answer.ends_with(&denied), "{answer:?}");
        // It has hung up, so it has to say that too.
        let head = String::from_utf8_lossy(&answer).to_lowercase();
        assert!(head.contains("\r\nconnection: close\r\n"), "{head}");
    }
}

/// A wrong address, or a hotel that wants to show a page first. What it says must not count as an
/// answer.
#[test]
fn only_the_server_can_answer() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let pages = [
        "200 OK\r\nContent-Length: 0\r\n\r\n",
        "200 OK\r\nContent-Length: 13\r\n\r\n<html></html>",
        "302 Found\r\nLocation: /other\r\nContent-Length: 0\r\n\r\n",
        // The right answer, but only the status 200 is one of the server.
        "302 Found\r\nLocation: /other\r\nContent-Length: 1\r\n\r\n\0",
        // The right answer, but with something behind it.
        "200 OK\r\nContent-Length: 2\r\n\r\n\0\0",
        // The right answer, but not all of it.
        "200 OK\r\nContent-Length: 2\r\n\r\n\0",
    ];
    let hotel = thread::spawn(move || {
        for page in pages {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = [0; 4096];
            assert!(stream.read(&mut request).unwrap() > 0);
            let answer = format!(
                "HTTP/1.1 {}",
                page.replacen("\r\n", "\r\nConnection: close\r\n", 1)
            );
            stream.write_all(answer.as_bytes()).unwrap();
        }
    });
    for page in pages {
        let result = Remote::new(&url, &[0; 32]).revoke(1);
        assert!(matches!(result, Err(Error::Failed(_))), "{page} {result:?}");
    }
    hotel.join().unwrap();
}

/// A server that can have so many open files. Usually it is 1,024.
fn start_with_files(folder: &Path, limit: usize) -> Process {
    let mut command = Command::new("sh");
    command.args(["-c", &format!("ulimit -n {limit} && exec \"$@\""), "sh"]);
    command.args([env!("CARGO_BIN_EXE_lagune-server"), "serve"]);
    command.arg(folder).arg("127.0.0.1:0");
    Process::spawn(command)
}

/// Every connection is an open file of the server, and it can only have so many. After that it
/// accepts nobody and cannot open a chunk either. No password is needed for that. Half of the
/// strangers never say all of it, the others wait until their password is hashed.
#[test]
fn strangers_lock_nobody_out() {
    let folder = empty_folder("silent");
    create_account(&folder, "ada");
    let process = start_with_files(&folder, 64);
    let url = process.url();
    let (_, token) = client::login(&url, "ada", PASSWORD, "laptop").unwrap();
    let connected = Remote::new(&url, &token);
    connected.put(b"bytes").unwrap();

    let login = protocol::encode(&("ada", "wrong", "stranger"));
    let strangers = (0..100).map(|number| {
        let mut stream = TcpStream::connect(&process.address).unwrap();
        let head = format!(
            "POST /login HTTP/1.1\r\nHost: cloud\r\nContent-Length: {}\r\n\r\n",
            login.len()
        );
        let len = login.len() - number % 2;
        stream.write_all(head.as_bytes()).unwrap();
        stream.write_all(&login[..len]).unwrap();
        stream
    });
    let strangers: Vec<_> = strangers.collect();
    // Until the server has accepted as many as it can.
    thread::sleep(Duration::from_secs(2));

    let new = Remote::new(&url, &token);
    for (who, device) in [("connected", connected), ("new", new)] {
        // In a thread, because a device that is not accepted waits without end.
        let (sender, answer) = mpsc::channel();
        thread::spawn(move || sender.send(device.put(b"bytes")));
        let answer = answer.recv_timeout(Duration::from_secs(10));
        assert!(matches!(answer, Ok(Ok(_))), "{who}: {answer:?}");
    }
    drop(strangers);
}

#[test]
fn strangers_take_no_connection_from_whoever_signs_in() {
    let folder = empty_folder("sign-ins-and-strangers");
    create_account(&folder, "ada");
    let process = start_with_files(&folder, 64);
    let login = protocol::encode(&("ada", PASSWORD, "laptop"));
    let head = format!(
        "POST /login HTTP/1.1\r\nHost: cloud\r\nContent-Length: {}\r\n\r\n",
        login.len()
    );
    let logins = (0..15).map(|_| {
        let mut stream = TcpStream::connect(&process.address).unwrap();
        let request = [head.as_bytes(), &login].concat();
        stream.write_all(&request).unwrap();
        stream
    });
    let mut logins: Vec<_> = logins.collect();
    let answer = |stream: &mut TcpStream| {
        let mut status = [0; 12];
        stream.read_exact(&mut status).unwrap();
        assert_eq!(&status, b"HTTP/1.1 200");
    };
    // As soon as one has its answer, the others stand in line.
    answer(&mut logins[0]);
    let strangers = (0..100).map(|_| TcpStream::connect(&process.address).unwrap());
    let strangers: Vec<_> = strangers.collect();
    for login in &mut logins[1..] {
        answer(login);
    }
    drop(strangers);
}

/// Where the server keeps the files of its only account.
fn only_account(folder: &Path) -> PathBuf {
    let mut entries = fs::read_dir(folder).unwrap();
    let account = entries.find_map(|entry| {
        let path = entry.unwrap().path();
        path.is_dir().then_some(path)
    });
    account.unwrap()
}

/// Replaces the only chunk of the only account by a pipe. Whoever reads it waits until somebody
/// writes into it. So a test knows how far the server is, and nothing takes long.
fn make_pipe(folder: &Path, chunk: &Hash) -> impl AsRef<Path> {
    let name = chunk.to_string();
    let pipe = only_account(folder).join(&name[..2]).join(name);
    fs::remove_file(&pipe).unwrap();
    let mut command = Command::new("mkfifo");
    assert!(
        command
            .arg(&pipe)
            .spawn()
            .unwrap()
            .wait()
            .unwrap()
            .success()
    );
    pipe
}

/// A thief can send a file that has the same chunk any number of times. To name it takes 32 bytes, to
/// read it again up to 4 MiB. So they could keep the server busy for hours, also after the owner has
/// revoked the device.
#[test]
fn the_work_for_a_device_ends_when_it_is_revoked() {
    let folder = empty_folder("endless");
    create_account(&folder, "ada");
    let process = Process::start(&folder);
    let url = process.url();
    let [(_, phone), (stolen, token)] =
        ["phone", "laptop"].map(|device| client::login(&url, "ada", PASSWORD, device).unwrap());
    let [phone, laptop] = [phone, token].map(|token| Remote::new(&url, &token));
    let chunk = laptop.put(b"bytes").unwrap();
    let pipe = make_pipe(&folder, &chunk);
    let op = Op::Create {
        id: FileId(1),
        parent: FileId::ROOT,
        name: "endless".into(),
        kind: Kind::File(Content(blake3::hash(b"bytesbytes").into())),
    };
    let (sender, answer) = mpsc::channel();
    thread::spawn(move || sender.send(laptop.sync(1, Cursor::START, &vec![(op, vec![chunk; 2])])));

    // Waits until the server reads the first one.
    let mut writer = fs::File::options().write(true).open(pipe).unwrap();
    phone.sign_out(PASSWORD, Some(stolen)).unwrap();
    writer.write_all(b"bytes").unwrap();
    drop(writer);
    // Nobody writes the second one.
    let answer = answer.recv_timeout(Duration::from_secs(20));
    assert!(answer.is_ok(), "the server still reads");
    assert_eq!(phone.sync(1, Cursor::START, &Vec::new()).unwrap(), []);
}

/// Each request keeps one of the 512 threads while the disk hangs, or while something else of the account
/// has its journal. Nothing of that is the business of another account.
#[test]
fn one_account_does_not_take_all_threads() {
    let _many = MANY.lock().unwrap_or_else(PoisonError::into_inner);
    let mut held_up = Vec::new();
    for what in [
        "get", "put", "chunks", "sync", "versions", "deleted", "restore",
    ] {
        let folder = empty_folder(&format!("all-threads-{what}"));
        create_account(&folder, "ada");
        // Each request is one, and the pipe that it waits for is another one.
        let process = start_with_files(&folder, 2048);
        let url = process.url();
        let (_, ada) = client::login(&url, "ada", PASSWORD, "laptop").unwrap();
        let chunk = Remote::new(&url, &ada).put(b"bytes").unwrap();
        make_pipe(&folder, &chunk);
        let journal = only_account(&folder).join("journal.sqlite");
        let journal = Connection::open(journal).unwrap();
        create_account(&folder, "bob");
        let (_, bob) = client::login(&url, "bob", PASSWORD, "laptop").unwrap();

        let ask = |what: &str, question: &[u8]| {
            let mut stream = TcpStream::connect(&process.address).unwrap();
            let head = format!(
                "POST /{what} HTTP/1.1\r\nHost: cloud\r\nAuthorization: Bearer {}\r\n\
                 Content-Length: {}\r\n\r\n",
                Hash::from_bytes(ada),
                question.len()
            );
            stream
                .write_all(&[head.as_bytes(), question].concat())
                .unwrap();
            stream
        };
        let edit = Op::Edit {
            id: FileId(1),
            content: Content(chunk.into()),
        };
        let mut requests = Vec::new();
        let question = match what {
            "get" => protocol::encode(&chunk),
            // The server looks whether it has them already.
            "put" => protocol::encode(&b"bytes".to_vec()),
            "sync" => protocol::encode(&(1i64, Cursor::START, vec![(edit, vec![chunk])])),
            _ => {
                // SQLite waits 5 seconds for this, and the server has the journal meanwhile.
                journal.execute_batch("BEGIN IMMEDIATE").unwrap();
                let nothing = protocol::Batch::new();
                let sync = |number: i64| {
                    ask(
                        "sync",
                        &protocol::encode(&(number, Cursor::START, &nothing)),
                    )
                };
                requests.extend((1..=4).map(sync));
                thread::sleep(Duration::from_millis(500));
                match what {
                    "versions" => protocol::encode(&"none"),
                    "deleted" => protocol::encode(&()),
                    "restore" => protocol::encode(&("none", 1i64)),
                    _ => protocol::encode(&Content(chunk.into())),
                }
            }
        };
        requests.extend((0..600).map(|_| ask(what, &question)));
        // Until as many of them as possible wait.
        thread::sleep(Duration::from_secs(1));

        // In a thread, because without a free one in the server, bob waits for all of them.
        let (sender, answer) = mpsc::channel();
        thread::spawn(move || {
            let bob = Remote::new(&url, &bob);
            let synced = bob.sync(1, Cursor::START, &Vec::new());
            sender.send(synced.and_then(|_| bob.versions("none")))
        });
        let answer = answer.recv_timeout(Duration::from_secs(3));
        if !matches!(answer, Ok(Ok(_))) {
            held_up.push((what, answer));
        }
        drop(requests);
    }
    assert!(held_up.is_empty(), "{held_up:?}");
}

/// The disk can hang. What is asked then is answered long after that.
#[test]
fn a_revoked_device_gets_no_chunk_that_it_asked_for_before() {
    let folder = empty_folder("late-chunk");
    create_account(&folder, "ada");
    let process = Process::start(&folder);
    let url = process.url();
    let [(_, phone), (stolen, token)] =
        ["phone", "laptop"].map(|device| client::login(&url, "ada", PASSWORD, device).unwrap());
    let [phone, laptop] = [phone, token].map(|token| Remote::new(&url, &token));
    let chunk = phone.put(b"bytes").unwrap();
    let pipe = make_pipe(&folder, &chunk);
    let answer = thread::spawn(move || laptop.get(&chunk));
    // Waits until the server reads it.
    let mut writer = fs::File::options().write(true).open(pipe).unwrap();
    phone.sign_out(PASSWORD, Some(stolen)).unwrap();
    writer.write_all(b"bytes").unwrap();
    drop(writer);
    let answer = answer.join().unwrap();
    assert!(is_denied(answer));
}

/// Each connection is an open file of this process too, which can usually have 1,024. So only one test
/// at a time has that many.
static MANY: Mutex<()> = Mutex::new(());

/// Each request holds one of the threads that wait for the disk, and to revoke the device needs one
/// too.
#[test]
fn a_device_that_keeps_the_server_busy_can_be_revoked() {
    let _many = MANY.lock().unwrap_or_else(PoisonError::into_inner);
    let folder = empty_folder("busy");
    create_account(&folder, "ada");
    // Each request is one, and the pipe that it waits for is another one.
    let process = start_with_files(&folder, 2048);
    let url = process.url();
    let [(_, phone), (stolen, token)] =
        ["phone", "laptop"].map(|device| client::login(&url, "ada", PASSWORD, device).unwrap());
    let chunk = Remote::new(&url, &token).put(b"bytes").unwrap();
    make_pipe(&folder, &chunk);
    let op = Op::Edit {
        id: FileId(1),
        content: Content(chunk.into()),
    };
    let question = protocol::encode(&(1i64, Cursor::START, vec![(op, vec![chunk])]));
    let head = format!(
        "POST /sync HTTP/1.1\r\nHost: cloud\r\nAuthorization: Bearer {}\r\n\
         Content-Length: {}\r\n\r\n",
        Hash::from_bytes(token),
        question.len()
    );
    // There are 512 threads.
    let requests = (0..600).map(|_| {
        let mut stream = TcpStream::connect(&process.address).unwrap();
        stream.write_all(head.as_bytes()).unwrap();
        stream.write_all(&question).unwrap();
        stream
    });
    let requests: Vec<_> = requests.collect();
    // Until as many of them as possible wait for the pipe.
    thread::sleep(Duration::from_secs(3));

    let (sender, answer) = mpsc::channel();
    let phone = Remote::new(&url, &phone);
    thread::spawn(move || sender.send(phone.sign_out(PASSWORD, Some(stolen))));
    let answer = answer.recv_timeout(Duration::from_secs(20));
    assert!(matches!(answer, Ok(Ok(()))), "{answer:?}");
    drop(requests);
}

/// Each reads the whole journal, and those of one account wait for each other. To revoke the device needs
/// a thread too.
#[test]
fn many_requests_for_versions_do_not_hold_up_others() {
    let _many = MANY.lock().unwrap_or_else(PoisonError::into_inner);
    let folder = empty_folder("many-versions");
    create_account(&folder, "ada");
    create_account(&folder, "bob");
    // Each request is one.
    let process = start_with_files(&folder, 2048);
    let [(_, ada), (_, bob)] =
        ["ada", "bob"].map(|name| client::login(&process.url(), name, PASSWORD, "laptop").unwrap());
    let create = |id: u128| Op::Create {
        id: FileId(id),
        parent: FileId::ROOT,
        name: id.to_string(),
        kind: Kind::Folder,
    };
    let batch = (1..=30_000).map(|id| (create(id), Vec::new())).collect();
    let remote = Remote::new(&process.url(), &ada);
    remote.sync(1, Cursor::START, &batch).unwrap();
    let start = Instant::now();
    assert_eq!(remote.versions("none").unwrap(), []);
    println!("one takes {:?}", start.elapsed());

    let question = protocol::encode(&"none");
    let head = format!(
        "POST /versions HTTP/1.1\r\nHost: cloud\r\nAuthorization: Bearer {}\r\n\
         Content-Length: {}\r\n\r\n",
        Hash::from_bytes(ada),
        question.len()
    );
    let ask = |_| {
        let mut stream = TcpStream::connect(&process.address).unwrap();
        stream
            .write_all(&[head.as_bytes(), &question].concat())
            .unwrap();
        stream
    };
    let requests: Vec<_> = (0..700).map(ask).collect();
    // In a thread, because without a free one in the server, bob waits for all of them.
    let (sender, answer) = mpsc::channel();
    let bob = Remote::new(&process.url(), &bob);
    thread::spawn(move || sender.send(bob.devices().is_ok()));
    let answer = answer.recv_timeout(Duration::from_secs(5));
    drop(requests);
    assert_eq!(answer, Ok(true));
}

/// Whether this is the process in which the test `name` should happen. If not, runs it in one of its
/// own with that variable, because those of this one cannot change while other tests run.
fn is_run_with(variable: &str, value: &OsStr, name: &str) -> bool {
    const INNER: &str = "NETWORK_TEST_INNER";
    if env::var_os(INNER).is_some() {
        return true;
    }
    let mut command = Command::new(env::current_exe().unwrap());
    command.args(["--exact", name, "--nocapture"]);
    let mut process = command
        .env(variable, value)
        .env(INNER, "1")
        .spawn()
        .unwrap();
    assert!(process.wait().unwrap().success());
    false
}

/// Passes everything on to `address`, as Caddy does. Returns its own port.
fn start_tls_proxy(
    address: &str,
    CertifiedKey { cert, signing_key }: CertifiedKey<KeyPair>,
) -> u16 {
    let key = PrivateKeyDer::Pkcs8(signing_key.serialize_der().into());
    let config = ServerConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider()))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![cert.der().clone()], key)
        .unwrap();
    let acceptor = TlsAcceptor::from(Arc::new(config));
    let address = address.to_owned();
    let runtime = Runtime::new().unwrap();
    let listener = runtime.block_on(net::TcpListener::bind("127.0.0.1:0"));
    let listener = listener.unwrap();
    let port = listener.local_addr().unwrap().port();
    thread::spawn(move || {
        runtime.block_on(async {
            loop {
                let (stream, _) = listener.accept().await.unwrap();
                let (acceptor, address) = (acceptor.clone(), address.clone());
                tokio::spawn(async move {
                    // Fails if the device does not trust the certificate.
                    let mut device = acceptor.accept(stream).await?;
                    let mut server = net::TcpStream::connect(address).await?;
                    copy_bidirectional(&mut device, &mut server).await
                });
            }
        })
    });
    port
}

/// The user has added one certificate to those that the system trusts, as for an authority of their
/// own. Anybody else could be between the device and the server.
#[test]
fn a_device_reaches_the_server_through_a_proxy_that_the_system_trusts() {
    let trusted = Path::new(env!("CARGO_TARGET_TMPDIR")).join("trusted.pem");
    let name = "a_device_reaches_the_server_through_a_proxy_that_the_system_trusts";
    if !is_run_with("SSL_CERT_FILE", trusted.as_ref(), name) {
        return;
    }
    let certificate = || generate_simple_self_signed(["localhost".to_owned()]).unwrap();
    let folder = empty_folder("proxy");
    create_account(&folder, "ada");
    let process = Process::start(&folder);
    let ours = certificate();
    fs::write(trusted, ours.cert.pem()).unwrap();
    let port = start_tls_proxy(&process.address, ours);
    let other = start_tls_proxy(&process.address, certificate());

    let url = format!("https://localhost:{port}");
    let (number, token) = client::login(&url, "ada", PASSWORD, "laptop").unwrap();
    for wrong in [
        format!("https://localhost:{other}"),
        format!("https://127.0.0.1:{port}"),
    ] {
        let result = client::login(&wrong, "ada", PASSWORD, "wrong");
        assert!(
            matches!(result, Err(Error::Failed(_))),
            "{wrong} {result:?}"
        );
    }
    let laptop = Remote::new(&url, &token);
    let chunk = vec![7; 4 * 1024 * 1024];
    let hash = laptop.put(&chunk).unwrap();
    assert!(laptop.get(&hash).unwrap() == chunk);
    assert_eq!(laptop.devices().unwrap(), [(number, "laptop".into())]);
}

/// The system takes 0.0.0.0 for this computer, but it is no address of it. So it can stand for
/// another one here, which could not tell whether something was sent.
#[test]
fn nothing_is_sent_to_another_computer_without_tls() {
    let listener = TcpListener::bind("0.0.0.0:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let (sender, connections) = mpsc::channel();
    thread::spawn(move || listener.incoming().try_for_each(|_| sender.send(())));
    // Many systems have this variable for all programs. The proxy would get the password even if the
    // server is on this computer.
    let proxy = format!("http://0.0.0.0:{port}");
    let name = "nothing_is_sent_to_another_computer_without_tls";
    if is_run_with("ALL_PROXY", proxy.as_ref(), name) {
        for result in [
            client::login(&proxy, "ada", PASSWORD, "laptop").map(drop),
            Remote::new(&proxy, &[0; 32]).revoke(1),
        ] {
            assert!(matches!(result, Err(Error::Failed(_))), "{result:?}");
        }
        let folder = empty_folder("plain");
        create_account(&folder, "ada");
        let process = Process::start(&folder);
        client::login(&process.url(), "ada", PASSWORD, "laptop").unwrap();
    }
    assert!(connections.try_recv().is_err());
}

/// Another computer that is gone from one moment on, without a word. With the option `IP_MINTTL`, its
/// system drops everything that may have come over a router, and that includes what is sent here. In
/// Python, because our own code may not be `unsafe`.
const VANISHING: &str = r#"
import socket, sys
def vanish(socket_):
    socket_.setsockopt(socket.IPPROTO_IP, 21, 255)
when = sys.argv[1]
listener = socket.create_server(("127.0.0.1", 0))
if when == "connecting":
    vanish(listener)
print(listener.getsockname()[1], flush=True)
if when in ["sending", "waiting"]:
    stream, _ = listener.accept()
    request = stream.recv(4096)
    while when == "waiting" and not request.endswith(b"\r\n\r\n\x02"):
        request += stream.recv(4096)
    vanish(stream)
sys.stdin.read()
"#;

#[test]
fn a_device_gives_up_on_a_dead_connection() {
    let gives_up = |when: &str| {
        let mut command = Command::new("python3");
        command.args(["-c", VANISHING, when]);
        let mut other = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut port = String::new();
        let mut stdout = BufReader::new(other.stdout.take().unwrap());
        stdout.read_line(&mut port).unwrap();
        // The other one accepts connections, but never says anything about a key.
        let scheme = if when == "agreeing on a key" {
            "https"
        } else {
            "http"
        };
        let remote = Remote::new(
            &format!("{scheme}://127.0.0.1:{}", port.trim_end()),
            &[0; 32],
        );
        let start = Instant::now();
        let result = if when == "sending" {
            remote.put(&vec![0; 1 << 26]).map(drop)
        } else {
            remote.revoke(1)
        };
        let time = start.elapsed();
        assert!(matches!(result, Err(Error::Failed(_))), "{when} {result:?}");
        // If it is faster, there was another reason.
        assert!(
            (20..60).contains(&time.as_secs()),
            "{when} {time:?} {result:?}"
        );
        drop(other.stdin.take());
        assert!(other.wait().unwrap().success());
    };
    thread::scope(|scope| {
        for when in ["connecting", "agreeing on a key", "sending", "waiting"] {
            scope.spawn(move || gives_up(when));
        }
    });
}

/// Something on the way may answer like that too, and then nobody should look for their phone.
#[test]
fn only_a_login_needs_a_code() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let server = thread::spawn(move || {
        let answer = b"HTTP/1.1 426 Upgrade Required\r\nContent-Length: 0\r\n\r\n";
        accept_revoke(&listener).write_all(answer).unwrap();
    });
    let result = Remote::new(&url, &[0; 32]).revoke(1);
    server.join().unwrap();
    assert!(matches!(result, Err(Error::Failed(_))), "{result:?}");
}

const DONE: &[u8] = b"HTTP/1.1 200 OK\r\nContent-Length: 1\r\n\r\n\0";

/// Accepts a connection and reads the request [`Remote::revoke`] of device 1.
fn accept_revoke(listener: &TcpListener) -> TcpStream {
    let (mut stream, _) = listener.accept().unwrap();
    let mut request = Vec::new();
    while !request.ends_with(b"\r\n\r\n\x02") {
        let mut bytes = [0; 4096];
        let len = stream.read(&mut bytes).unwrap();
        assert!(len > 0, "{request:?}");
        request.extend(&bytes[..len]);
    }
    stream
}

/// For example because the server was started again. The device cannot see that as an answer to its
/// next request, so it has to look before.
#[test]
fn a_device_connects_again_if_the_server_hung_up_between_two_requests() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let (sender, hung_up) = mpsc::channel();
    let server = thread::spawn(move || {
        for _ in 0..2 {
            let mut stream = accept_revoke(&listener);
            stream.write_all(DONE).unwrap();
            // Only to let go of it is not enough: a process that another test starts has a copy of
            // it for a moment.
            stream.shutdown(Shutdown::Both).unwrap();
            sender.send(()).unwrap();
        }
    });
    let remote = Remote::new(&url, &[0; 32]);
    for _ in 0..2 {
        remote.revoke(1).unwrap();
        hung_up.recv().unwrap();
    }
    server.join().unwrap();
}

/// It has to read all of a large file again before it answers, which can take minutes. The device
/// would send the same request again and again if it gave up.
#[test]
fn a_device_waits_for_a_server_that_takes_its_time() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let server = thread::spawn(move || {
        let mut stream = accept_revoke(&listener);
        // Longer than it may take until a dead connection is noticed.
        thread::sleep(Duration::from_secs(65));
        stream.write_all(DONE).unwrap();
    });
    Remote::new(&url, &[0; 32]).revoke(1).unwrap();
    server.join().unwrap();
}

/// Passes on to `port`, but only the first `up` bytes of the device and the first `down` for it.
/// Returns its own port.
fn start_cutting(port: u16, up: u64, down: u64) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let own = listener.local_addr().unwrap().port();
    let pass = |from: &TcpStream, mut to: &TcpStream, len| {
        // Fails if the other direction was cut.
        let _ = std::io::copy(&mut Read::take(from, len), &mut to);
        let _ = from.shutdown(Shutdown::Both);
        let _ = to.shutdown(Shutdown::Both);
    };
    thread::spawn(move || {
        for device in listener.incoming() {
            let device = device.unwrap();
            let server = TcpStream::connect(("127.0.0.1", port)).unwrap();
            thread::scope(|scope| {
                scope.spawn(|| pass(&server, &device, down));
                pass(&device, &server, up);
            });
        }
    });
    own
}

/// Wherever it is cut, during the handshake or in the middle of a chunk, half of something never
/// counts as all of it.
#[test]
fn a_connection_with_tls_can_end_at_any_moment() {
    let trusted = Path::new(env!("CARGO_TARGET_TMPDIR")).join("cut.pem");
    let name = "a_connection_with_tls_can_end_at_any_moment";
    if !is_run_with("SSL_CERT_FILE", trusted.as_ref(), name) {
        return;
    }
    let folder = empty_folder("cut");
    create_account(&folder, "ada");
    let process = Process::start(&folder);
    let ours = generate_simple_self_signed(["localhost".to_owned()]).unwrap();
    fs::write(trusted, ours.cert.pem()).unwrap();
    let port = start_tls_proxy(&process.address, ours);
    let (_, token) = client::login(&process.url(), "ada", PASSWORD, "laptop").unwrap();
    let remote = |port| Remote::new(&format!("https://localhost:{port}"), &token);
    let whole = remote(port);

    let chunk = |first: usize| {
        let mut chunk = vec![7; 1024 * 1024];
        chunk[0] = first as u8;
        chunk
    };
    let all = u64::MAX;
    let old = whole.put(&chunk(255)).unwrap();
    for (number, len) in [0, 3, 100, 700, 1500, 5000, 100_000, 1_000_000]
        .into_iter()
        .enumerate()
    {
        let result = remote(start_cutting(port, all, len)).get(&old);
        assert!(matches!(result, Err(Error::Failed(_))), "get {len}");
        let new = chunk(number);
        let result = remote(start_cutting(port, len, all)).put(&new);
        assert!(matches!(result, Err(Error::Failed(_))), "put {len}");
        let result = whole.get(&blake3::hash(&new));
        assert!(
            matches!(result, Err(Error::Refused(Refusal::Missing(_)))),
            "put {len}"
        );
    }
    // Cut while the second or third chunk is on the way.
    let later = remote(start_cutting(port, all, 2_500_000));
    let results: Vec<_> = (0..4).map(|_| later.get(&old)).collect();
    for bytes in results.iter().flatten() {
        assert!(*bytes == chunk(255));
    }
    assert!(results[0].is_ok());
}

/// An old device must not send a new server its two numbers the other way round. If both sides
/// change, no other test notices it.
#[test]
fn what_a_device_asks_never_changes() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let server = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let limit = Some(Duration::from_secs(5));
        stream.set_read_timeout(limit).unwrap();
        let expected = [&[2, 4][..], &[8; 32], &[1, 3, 200, 1, 1], &[9; 32]].concat();
        let mut request = Vec::new();
        while !request.ends_with(&expected) {
            let mut part = [0; 4096];
            let len = stream.read(&mut part).expect("it sends something else");
            assert!(len > 0);
            request.extend(&part[..len]);
        }
        assert!(request.starts_with(b"POST /sync HTTP/1.1\r\n"));
        let answer = b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n\0\0";
        stream.write_all(answer).unwrap();
    });
    let batch = vec![(Op::Delete { id: FileId(200) }, vec![Hash::from([9; 32])])];
    let cursor = Cursor {
        seen: 2,
        check: Hash::from([8; 32]),
    };
    let entries = Remote::new(&url, &[0; 32]).sync(1, cursor, &batch);
    server.join().unwrap();
    assert_eq!(entries.unwrap(), []);
}
