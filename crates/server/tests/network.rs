mod common;

use std::{
    fs,
    io::{Read, Write},
    net::TcpStream,
    thread,
    time::{Duration, Instant},
};

use blake3::Hash;
use client::{Error, Remote};
use common::{PASSWORD, Process, create_account, empty_folder};
use engine::{Content, FileId, Kind, Op};
use protocol::Refusal;
use server::Accounts;

fn is_denied<T>(result: Result<T, Error>) -> bool {
    matches!(result, Err(Error::Refused(Refusal::Denied)))
}

/// Only the beginning of a request, as over a slow line. The server says when it wants the body.
fn start_sending(address: &str, token: &str, sent: &[u8], len: usize) -> TcpStream {
    let mut stream = TcpStream::connect(address).unwrap();
    let head = format!(
        "POST /put HTTP/1.1\r\nHost: {address}\r\nAuthorization: Bearer {token}\r\n\
         Content-Length: {len}\r\nExpect: 100-continue\r\nConnection: close\r\n\r\n"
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
    let chunks = vec![sender.put(&chunk).unwrap(); 32];
    let content = Content(blake3::hash(&chunk.repeat(chunks.len())).into());
    let op = Op::Create {
        id: FileId(1),
        parent: FileId::ROOT,
        name: "large".into(),
        kind: Kind::File(content),
    };
    let start = Instant::now();
    let sending = thread::spawn(move || {
        let entries = sender.sync(1, 0, &vec![(op, chunks)]).unwrap();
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
            other.sync(number, 0, &Vec::new()).unwrap();
            longest = longest.max(start.elapsed());
        }
    }
    let whole = sending.join().unwrap();
    assert!(longest < whole / 4, "waited {longest:?} of {whole:?}");
    drop(half);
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
    phone.revoke(stolen).unwrap();
    assert!(names(phone.devices().unwrap()).eq(["phone"]));

    for denied in [laptop, Remote::new(&url, &[0; 32])] {
        // The server hangs up in the middle of this, so the device learns the reason only when it
        // asks again.
        denied.put(&vec![0; 4 * 1024 * 1024]).unwrap_err();
        assert!(is_denied(denied.sync(1, 0, &Vec::new())));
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
    phone.revoke(stolen).unwrap();
    stream.write_all(&body).unwrap();
    let mut answer = Vec::new();
    stream.read_to_end(&mut answer).unwrap();
    let denied = protocol::encode(&Err::<(), _>(Refusal::Denied));
    assert!(answer.ends_with(&denied), "{answer:?}");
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
    laptop.sync(1, 0, &quarter).unwrap();
    let time = start.elapsed();
    let sending = thread::spawn(move || laptop.sync(2, 1, &large));
    thread::sleep(time);
    phone.revoke(stolen).unwrap();
    let secret = Op::Create {
        id: FileId(3),
        parent: FileId::ROOT,
        name: "secret".into(),
        kind: Kind::Folder,
    };
    let entries = phone.sync(1, 1, &vec![(secret, Vec::new())]).unwrap();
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
    }
}

/// A wrong address, or a hotel that wants to show a page first. What it says must not count as an
/// answer.
#[test]
fn only_the_server_can_answer() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let pages = [
        "200 OK\r\nContent-Length: 0\r\n\r\n",
        "200 OK\r\nContent-Length: 13\r\n\r\n<html></html>",
        "302 Found\r\nLocation: /other\r\nContent-Length: 0\r\n\r\n",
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
