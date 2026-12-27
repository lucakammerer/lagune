//! What a browser gets from the real program. It says itself where a request comes from, in
//! `Sec-Fetch-Site`, so here the tests do.

mod common;

use std::{
    collections::BTreeMap,
    fs,
    io::{self, Read, Write},
    net::TcpStream,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicUsize, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

use blake3::Hash;
use client::Remote;
use common::{PASSWORD, Process, create_account, empty_folder};
use engine::{Content, FileId, Kind, Op};
use protocol::{Cursor, Refusal};
use serde_json::{Value, json};
use ureq::{Agent, http::Request};

const WEB: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../web");

/// Stands for the token in `recorded.json`, because every login gives another one.
const TOKEN: &str = "7777777777777777777777777777777777777777777777777777777777777777";

const ROOT: &str = "00000000000000000000000000000000";

struct Answer {
    status: u16,
    headers: BTreeMap<String, String>,
    /// Fails if the answer broke off.
    body: Result<Vec<u8>, ureq::Error>,
}

/// `ask` is for example `GET /web/file/…`.
fn ask(process: &Process, ask: &str, headers: &[(&str, &str)], body: &[u8]) -> Answer {
    let (method, path) = ask.split_once(' ').unwrap();
    let mut request = Request::builder()
        .method(method)
        .uri(format!("{}{path}", process.url()));
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    let agent: Agent = Agent::config_builder()
        .http_status_as_error(false)
        .max_redirects(0)
        .build()
        .into();
    let mut answer = if method == "GET" {
        agent.run(request.body(()).unwrap()).unwrap()
    } else {
        agent.run(request.body(body).unwrap()).unwrap()
    };
    let headers = answer.headers().iter();
    Answer {
        status: answer.status().into(),
        headers: headers
            .map(|(name, value)| (name.to_string(), value.to_str().unwrap().into()))
            .collect(),
        body: answer
            .body_mut()
            .with_config()
            .limit(u64::MAX)
            .read_to_vec(),
    }
}

const APP: (&str, &str) = ("sec-fetch-site", "same-origin");

const BROWSER: &str = "Web browser, 2026-12-25 21:40";

/// The cookie of a browser that is logged in now.
fn login(process: &Process, name: &str) -> String {
    let login = json!({ "name": name, "password": PASSWORD, "device": BROWSER }).to_string();
    let headers = [APP, ("content-type", "application/json")];
    let answer = ask(process, "POST /web/login", &headers, login.as_bytes());
    let cookie = &answer.headers["set-cookie"];
    cookie.split(';').next().unwrap().into()
}

fn place(id: u128, name: &str) -> String {
    json!({ "id": format!("{id:032x}"), "parent": ROOT, "name": name }).to_string()
}

fn file(id: u128, parent: u128, name: &str, bytes: &[u8]) -> (Op, Vec<Hash>) {
    let hash = blake3::hash(bytes);
    let op = Op::Create {
        id: FileId(id),
        parent: FileId(parent),
        name: name.into(),
        kind: Kind::File(Content(hash.into())),
    };
    (op, vec![hash])
}

fn device(process: &Process, name: &str) -> Remote {
    let (_, token) = client::login(&process.url(), name, PASSWORD, "laptop").unwrap();
    Remote::new(&process.url(), &token)
}

/// The folder of the only account.
fn account(folder: &Path) -> PathBuf {
    let mut entries = fs::read_dir(folder).unwrap();
    let account = entries.find_map(|entry| {
        let path = entry.unwrap().path();
        path.is_dir().then_some(path)
    });
    account.unwrap()
}

fn damage(folder: &Path, chunk: &Hash) {
    let name = chunk.to_string();
    let chunk = account(folder).join(&name[..2]).join(&name);
    assert!(chunk.exists());
    fs::write(chunk, "damaged").unwrap();
}

const PNG: &str = "89504e470d0a1a0a0000000d49484452000000080000000808020000004b6d29dc00000011494441\
    5478da633048388015310c2d0900aea854011cd0d4c10000000049454e44ae426082";

/// What a device has sent before. Some of it is from somebody who wants to run scripts in the browsers
/// of others.
fn fill(process: &Process) {
    let folder = |id, name: &str| {
        let op = Op::Create {
            id: FileId(id),
            parent: FileId::ROOT,
            name: name.into(),
            kind: Kind::Folder,
        };
        (op, Vec::new())
    };
    let attack =
        "<script>document.title = 'attacked'; fetch('/web/logout', { method: 'POST' })</script>";
    let long = format!("{}.exe", "long ".repeat(200));
    let svg = "<svg xmlns='http://www.w3.org/2000/svg' onload='document.title = \"attacked\"'/>";
    let files = [
        (3, 1, "hello.txt", "Hello, wörld!\n".into()),
        (4, 0, "blue.png", unhex(PNG)),
        (
            5,
            0,
            "<img src=x onerror=\"document.title='attacked'\">.txt",
            b"harmless".into(),
        ),
        (6, 0, "page.html", attack.into()),
        (7, 0, "drawing.svg", svg.into()),
        (8, 0, "fake.png", attack.into()),
        (9, 0, "invoice\u{202e}gnp.exe", b"MZ\0\xff".into()),
        (11, 10, "a\u{200b}.txt", b"harmless".into()),
        (12, 10, "a.txt", b"harmless".into()),
        (13, 10, " a.txt", b"harmless".into()),
        (14, 10, "line\nbreak.txt", b"harmless".into()),
        (15, 10, "שלום.txt", b"harmless".into()),
        (16, 10, &*long, b"harmless".into()),
        (17, 10, "   ", b"harmless".into()),
        (18, 10, "\u{3164}", b"harmless".into()),
    ]
    .map(|(id, parent, name, bytes): (_, _, _, Vec<u8>)| (id, parent, name, bytes));
    let device = device(process, "ada");
    let mut batch = vec![
        folder(1, "Documents"),
        folder(2, "\"><img src=x onerror=\"document.title='attacked'\">"),
        folder(10, "Names"),
    ];
    for (id, parent, name, bytes) in &files {
        device.put(bytes).unwrap();
        batch.push(file(*id, *parent, name, bytes));
    }
    device.sync(1, Cursor::START, &batch).unwrap();
}

fn unhex(hex: &str) -> Vec<u8> {
    let digits: Vec<_> = hex.chars().filter_map(|digit| digit.to_digit(16)).collect();
    let pairs = digits.chunks(2);
    pairs.map(|pair| (pair[0] * 16 + pair[1]) as u8).collect()
}

/// The browser tests run where there is no Rust. There, a stand-in gives the answers that are in this
/// file. So this asks the real program the same things in the same order.
#[test]
fn the_answers_for_the_browser_tests_are_real() {
    let folder = empty_folder("recorded");
    create_account(&folder, "ada");
    let process = Process::start(&folder);
    fill(&process);

    let recorded = fs::read_to_string(Path::new(WEB).join("tests/recorded.json")).unwrap();
    let recorded: Vec<Value> = serde_json::from_str(&recorded).unwrap();
    let mut token = String::from(TOKEN);
    let mut real = Vec::new();
    for exchange in &recorded {
        let headers: Vec<_> = exchange["headers"]
            .as_object()
            .unwrap()
            .iter()
            .map(|(name, value)| (name, value.as_str().unwrap().replace(TOKEN, &token)))
            .collect();
        let headers: Vec<_> = headers
            .iter()
            .map(|(n, v)| (n.as_str(), v.as_str()))
            .collect();
        let body = exchange["body"].as_str().unwrap_or_default();
        let what = exchange["ask"].as_str().unwrap();
        let mut answer = ask(&process, what, &headers, body.as_bytes());

        let cookie = answer.headers.get_mut("set-cookie");
        if let Some(cookie) = cookie.filter(|cookie| !cookie.contains("Max-Age=0")) {
            token = cookie.split(['=', ';']).nth(1).unwrap().into();
            *cookie = cookie.replace(&token, TOKEN);
        }
        for different in ["date", "content-length", "transfer-encoding"] {
            answer.headers.remove(different);
        }
        let mut real_answer = json!({ "status": answer.status, "headers": answer.headers });
        let bytes = answer.body.unwrap();
        if let Some(file) = exchange["answer"]["file"].as_str() {
            assert!(
                bytes == fs::read(Path::new(WEB).join(file)).unwrap(),
                "{file}"
            );
            real_answer["file"] = file.into();
        } else if let Ok(text) = str::from_utf8(&bytes) {
            real_answer["text"] = text.into();
        } else {
            let hex: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
            real_answer["hex"] = hex.into();
        }
        let mut exchange = exchange.clone();
        exchange["answer"] = real_answer;
        real.push(exchange);
    }
    if real != recorded {
        // To record: put this into the file, after a look at what changed.
        println!("{}", serde_json::to_string_pretty(&real).unwrap());
        panic!("the answers in web/tests/recorded.json are not those of the server");
    }
}

#[test]
fn only_the_app_gets_an_answer_with_the_cookie() {
    let folder = empty_folder("cross-site");
    create_account(&folder, "ada");
    create_account(&folder, "bob");
    let process = Process::start(&folder);
    fill(&process);
    let cookie = login(&process, "ada");
    let file = format!("GET /web/file/{:032x}", 4);
    let place = place(20, "new");
    let asks = [
        &format!("GET /web/folder/{ROOT}"),
        &file,
        "POST /web/upload",
        "POST /web/logout",
        // Or a page of somebody else could sign in as them, and get what is uploaded then.
        "POST /web/login",
    ];
    for from in [None, Some("none"), Some("same-site"), Some("cross-site")] {
        for what in asks {
            let mut headers = vec![("cookie", &*cookie), ("cloud-file", &*place)];
            headers.extend(from.map(|from| ("sec-fetch-site", from)));
            let answer = ask(&process, what, &headers, b"");
            assert_eq!(answer.status, 403, "{what} {from:?}");
            assert!(!answer.headers.contains_key("access-control-allow-origin"));
        }
    }
    // The cookie of somebody else, and none at all.
    let bob = login(&process, "bob");
    let status = |headers: &[_]| ask(&process, &file, headers, b"").status;
    assert_eq!(status(&[APP, ("cookie", &bob)]), 404);
    assert_eq!(status(&[APP]), 401);
    assert_eq!(status(&[APP, ("cookie", &cookie)]), 200);

    // The routes for devices do not know cookies, or a form of another page could use them.
    let denied = protocol::encode(&Err::<(), _>(Refusal::Denied));
    let answer = ask(&process, "POST /devices", &[APP, ("cookie", &cookie)], b"");
    assert_eq!(answer.body.unwrap(), denied);

    let logout = ask(
        &process,
        "POST /web/logout",
        &[APP, ("cookie", &cookie)],
        b"",
    );
    assert_eq!(logout.status, 200);
    assert_eq!(status(&[APP, ("cookie", &cookie)]), 401);
}

/// Several chunks, cut in the same places as on a device, so that nobody sends them again.
#[test]
fn an_uploaded_file_is_that_of_a_device() {
    let folder = empty_folder("upload");
    create_account(&folder, "ada");
    let process = Process::start(&folder);
    let cookie = login(&process, "ada");
    let mut bytes = Vec::new();
    for number in 0_u32..200_000 {
        bytes.extend(blake3::hash(&number.to_le_bytes()).as_bytes());
    }
    for (id, bytes) in [(20, &*bytes), (21, b"")] {
        let place = place(id, &format!("file {id}"));
        let headers = [APP, ("cookie", &*cookie), ("cloud-file", &*place)];
        assert_eq!(
            ask(&process, "POST /web/upload", &headers, bytes).status,
            200
        );

        let what = format!("GET /web/file/{id:032x}");
        let answer = ask(&process, &what, &[APP, ("cookie", &cookie)], b"");
        assert!(answer.body.unwrap() == bytes);
    }
    let device = device(&process, "ada");
    let chunks: Vec<_> = storage::chunks(&*bytes)
        .map(|chunk| blake3::hash(&chunk.unwrap()))
        .collect();
    assert!(chunks.len() > 1);
    let content = Content(blake3::hash(&bytes).into());
    assert_eq!(device.chunks(content).unwrap(), Some(chunks.clone()));
    let journal = device.sync(1, Cursor::START, &Vec::new()).unwrap();
    assert_eq!(journal.len(), 2);

    // A damaged chunk is never bytes, and half a file does not look like a whole one.
    damage(&folder, chunks.last().unwrap());
    let what = format!("GET /web/file/{:032x}", 20);
    let answer = ask(&process, &what, &[APP, ("cookie", &cookie)], b"");
    answer.body.unwrap_err();
}

/// If the answer is lost, nobody knows that the file is there. A second try is no conflict then.
#[test]
fn the_same_upload_twice_is_one_file() {
    let folder = empty_folder("twice");
    create_account(&folder, "ada");
    let process = Process::start(&folder);
    let cookie = login(&process, "ada");
    let upload = |id, bytes: &[u8]| {
        let place = place(id, "file");
        let headers = [APP, ("cookie", &*cookie), ("cloud-file", &*place)];
        ask(&process, "POST /web/upload", &headers, bytes).status
    };
    // The browser sends the same request again, then its user chooses the file again.
    for id in [20, 20, 21] {
        assert_eq!(upload(id, b"bytes"), 200);
    }
    assert_eq!(upload(22, b"other bytes"), 409);
    // The same id for something else is no second try.
    let place = place(20, "other");
    let headers = [APP, ("cookie", &*cookie), ("cloud-file", &*place)];
    let answer = ask(&process, "POST /web/upload", &headers, b"bytes");
    assert_eq!(answer.status, 409);
    let journal = device(&process, "ada")
        .sync(1, Cursor::START, &Vec::new())
        .unwrap();
    assert_eq!(journal.len(), 1);
}

#[test]
fn an_upload_that_breaks_off_is_no_file() {
    let folder = empty_folder("broken");
    create_account(&folder, "ada");
    let process = Process::start(&folder);
    let cookie = login(&process, "ada");
    let place = place(20, "half");
    // Too few bytes, and a connection that says nonsense in the middle.
    for body in [
        "Content-Length: 9\r\n\r\nhalf",
        "Transfer-Encoding: chunked\r\n\r\n4\r\nhalf\r\n?",
    ] {
        let mut stream = TcpStream::connect(&process.address).unwrap();
        let request = format!(
            "POST /web/upload HTTP/1.1\r\nHost: cloud\r\nSec-Fetch-Site: same-origin\r\n\
             Cookie: {cookie}\r\nCloud-File: {place}\r\n{body}"
        );
        stream.write_all(request.as_bytes()).unwrap();
        stream.shutdown(std::net::Shutdown::Write).unwrap();
        let mut answer = Vec::new();
        stream.read_to_end(&mut answer).unwrap();
        assert!(!answer.starts_with(b"HTTP/1.1 200"));
    }
    // This one has the same name, so it is refused if there is a half one.
    let headers = [APP, ("cookie", &*cookie), ("cloud-file", &*place)];
    assert_eq!(
        ask(&process, "POST /web/upload", &headers, b"whole").status,
        200
    );
    let journal = device(&process, "ada")
        .sync(1, Cursor::START, &Vec::new())
        .unwrap();
    assert_eq!(journal.len(), 1);
}

/// The server has 512 threads for work that waits. Browsers on slow lines must not take all of them.
#[test]
fn others_get_answers_while_browsers_upload_slowly() {
    let folder = empty_folder("slow-uploads");
    create_account(&folder, "ada");
    create_account(&folder, "bob");
    let process = Process::start(&folder);
    let cookie = login(&process, "ada");
    let mut uploads: Vec<_> = (0..520)
        .map(|id| {
            let mut stream = TcpStream::connect(&process.address).unwrap();
            let request = format!(
                "POST /web/upload HTTP/1.1\r\nHost: cloud\r\nSec-Fetch-Site: same-origin\r\n\
                 Cookie: {cookie}\r\nCloud-File: {}\r\nContent-Length: 5\r\n\r\nhalf",
                place(20 + id, &format!("file {id}"))
            );
            stream.write_all(request.as_bytes()).unwrap();
            stream
        })
        .collect();
    thread::sleep(Duration::from_secs(1));
    let (sender, answer) = mpsc::channel();
    let url = process.url();
    thread::spawn(move || sender.send(client::login(&url, "bob", PASSWORD, "laptop").is_ok()));
    assert_eq!(answer.recv_timeout(Duration::from_secs(10)), Ok(true));

    // Nor may silent ones keep the places of others for ever.
    let timeout = Some(Duration::from_secs(100));
    uploads[0].set_read_timeout(timeout).unwrap();
    let mut start = [0; 12];
    uploads[0].read_exact(&mut start).unwrap();
    assert_eq!(&start, b"HTTP/1.1 500");
}

/// Somebody may have locked out a stolen computer while it is still sending.
#[test]
fn a_revoked_browser_uploads_nothing() {
    let folder = empty_folder("revoked-browser");
    create_account(&folder, "ada");
    let process = Process::start(&folder);
    let cookie = login(&process, "ada");
    let mut stream = TcpStream::connect(&process.address).unwrap();
    let request = format!(
        "POST /web/upload HTTP/1.1\r\nHost: cloud\r\nSec-Fetch-Site: same-origin\r\nCookie: {cookie}\r\n\
         Cloud-File: {}\r\nConnection: close\r\nContent-Length: 5\r\nExpect: 100-continue\r\n\r\n",
        place(20, "late")
    );
    stream.write_all(request.as_bytes()).unwrap();
    // The server says this when it starts to read, so it has checked the cookie already.
    let mut started = [0; 25];
    stream.read_exact(&mut started).unwrap();
    assert!(started.starts_with(b"HTTP/1.1 100"));

    let laptop = device(&process, "ada");
    let devices = laptop.devices().unwrap();
    let browser = devices.iter().find(|(_, name)| name == BROWSER);
    laptop.revoke(browser.unwrap().0).unwrap();
    stream.write_all(b"bytes").unwrap();
    let mut answer = String::new();
    stream.read_to_string(&mut answer).unwrap();
    assert!(answer.starts_with("HTTP/1.1 401"), "{answer}");
    assert_eq!(laptop.sync(1, Cursor::START, &Vec::new()).unwrap(), []);
}

/// Only the head of an upload, so that the test decides when the bytes come.
fn start_upload(address: &str, cookie: &str, place: &str, len: usize) -> io::Result<TcpStream> {
    let mut stream = TcpStream::connect(address)?;
    let head = format!(
        "POST /web/upload HTTP/1.1\r\nHost: cloud\r\nSec-Fetch-Site: same-origin\r\nCookie: {cookie}\r\n\
         Cloud-File: {place}\r\nConnection: close\r\nContent-Length: {len}\r\n\r\n"
    );
    stream.write_all(head.as_bytes())?;
    Ok(stream)
}

/// Bytes that are nowhere else, always the same for a number.
fn some_bytes(number: u128, len: usize) -> Vec<u8> {
    let mut bytes = vec![0; len];
    let mut hasher = blake3::Hasher::new();
    hasher.update(&number.to_le_bytes());
    hasher.finalize_xof().fill(&mut bytes);
    bytes
}

/// HTTP/1.0 has no sign for the end of an answer whose length nobody knows. nginx asks like that before
/// 1.29.7, unless its configuration says something else.
#[test]
fn half_a_file_never_looks_like_a_whole_one() {
    let folder = empty_folder("half-a-file");
    create_account(&folder, "ada");
    let process = Process::start(&folder);
    let laptop = device(&process, "ada");
    let parts = [some_bytes(1, 300_000), some_bytes(2, 300_000)];
    let chunks: Vec<_> = parts.iter().map(|part| laptop.put(part).unwrap()).collect();
    let (create, _) = file(20, 0, "file", &parts.concat());
    laptop
        .sync(1, Cursor::START, &vec![(create, chunks.clone())])
        .unwrap();
    damage(&folder, &chunks[1]);

    let cookie = login(&process, "ada");
    let mut stream = TcpStream::connect(&process.address).unwrap();
    let request = format!(
        "GET /web/file/{:032x} HTTP/1.0\r\nSec-Fetch-Site: same-origin\r\nCookie: {cookie}\r\n\r\n",
        20
    );
    stream.write_all(request.as_bytes()).unwrap();
    let mut answer = Vec::new();
    let end = stream.read_to_end(&mut answer);
    let head = String::from_utf8_lossy(&answer[..answer.len().min(1000)]).to_lowercase();
    let looks_whole = head.split(' ').nth(1) == Some("200") && !head.contains("content-length");
    assert!(
        end.is_err() || !looks_whole,
        "{} bytes without any sign that this is not all of it",
        answer.len()
    );
}

/// A download can take hours, and a stolen computer must not get the rest of it.
#[test]
fn a_revoked_browser_gets_no_more_of_a_file() {
    let folder = empty_folder("revoked-download");
    create_account(&folder, "ada");
    let process = Process::start(&folder);
    let laptop = device(&process, "ada");
    // Much more than the system keeps for a connection.
    let chunk = vec![7; 4 * 1024 * 1024];
    let whole = chunk.repeat(16);
    let (create, _) = file(20, 0, "large", &whole);
    let chunks = vec![laptop.put(&chunk).unwrap(); 16];
    laptop
        .sync(1, Cursor::START, &vec![(create, chunks)])
        .unwrap();

    let cookie = login(&process, "ada");
    let mut stream = TcpStream::connect(&process.address).unwrap();
    let request = format!(
        "GET /web/file/{:032x} HTTP/1.1\r\nHost: cloud\r\nSec-Fetch-Site: same-origin\r\n\
         Cookie: {cookie}\r\nConnection: close\r\n\r\n",
        20
    );
    stream.write_all(request.as_bytes()).unwrap();
    let mut start = [0; 1000];
    stream.read_exact(&mut start).unwrap();
    assert!(start.starts_with(b"HTTP/1.1 200"));

    let devices = laptop.devices().unwrap();
    let browser = devices.iter().find(|(_, name)| name != "laptop");
    laptop.revoke(browser.unwrap().0).unwrap();
    let mut rest = Vec::new();
    let _ = stream.read_to_end(&mut rest);
    assert!(rest.len() < whole.len(), "it got everything");
    assert!(!rest.ends_with(b"\r\n0\r\n\r\n"), "it looks whole");
}

/// An upload has no limit, so it could fill the disk for everybody.
#[test]
fn a_revoked_browser_cannot_go_on_with_its_upload() {
    let folder = empty_folder("revoked-upload");
    create_account(&folder, "ada");
    let process = Process::start(&folder);
    let laptop = device(&process, "ada");
    let cookie = login(&process, "ada");
    let stream = start_upload(&process.address, &cookie, &place(20, "endless"), 1 << 40);
    let mut stream = stream.unwrap();
    let account = account(&folder);
    stream.write_all(&some_bytes(1, 8_000_000)).unwrap();
    while count_chunks(&account) == 0 {
        thread::sleep(Duration::from_millis(1));
    }

    let devices = laptop.devices().unwrap();
    let browser = devices.iter().find(|(_, name)| name != "laptop");
    laptop.revoke(browser.unwrap().0).unwrap();
    // Enough for another chunk, whatever had arrived. The server may hang up before it has all of it.
    let _ = stream.write_all(&some_bytes(2, 12_000_000));
    let patience = Some(Duration::from_secs(20));
    stream.set_read_timeout(patience).unwrap();
    let mut start = [0; 12];
    let answer = stream.read_exact(&mut start);
    answer.expect("the server waits for more");
    assert_eq!(&start, b"HTTP/1.1 401");
}

/// It has no chunk, so nobody asks for the token again before the journal does.
#[test]
fn a_revoked_browser_creates_not_even_an_empty_file() {
    let folder = empty_folder("revoked-empty");
    create_account(&folder, "ada");
    let process = Process::start(&folder);
    let laptop = device(&process, "ada");
    let cookie = login(&process, "ada");
    let mut stream = TcpStream::connect(&process.address).unwrap();
    let head = format!(
        "POST /web/upload HTTP/1.1\r\nHost: cloud\r\nSec-Fetch-Site: same-origin\r\nCookie: {cookie}\r\n\
         Cloud-File: {}\r\nConnection: close\r\nTransfer-Encoding: chunked\r\n\
         Expect: 100-continue\r\n\r\n",
        place(20, "empty")
    );
    stream.write_all(head.as_bytes()).unwrap();
    let mut started = [0; 25];
    stream.read_exact(&mut started).unwrap();
    assert!(started.starts_with(b"HTTP/1.1 100"));

    let devices = laptop.devices().unwrap();
    let browser = devices.iter().find(|(_, name)| name != "laptop");
    laptop.revoke(browser.unwrap().0).unwrap();
    stream.write_all(b"0\r\n\r\n").unwrap();
    let mut answer = String::new();
    stream.read_to_string(&mut answer).unwrap();
    assert!(answer.starts_with("HTTP/1.1 401"), "{answer}");
    assert_eq!(laptop.sync(1, Cursor::START, &Vec::new()).unwrap(), []);
}

/// Names are taken all the time, for example if somebody uploads a folder of photos again.
#[test]
fn a_taken_name_takes_no_longer_than_a_free_one() {
    let folder = empty_folder("taken");
    create_account(&folder, "ada");
    let process = Process::start(&folder);
    let entries = 50_000;
    let batch = (0..entries)
        .map(|number| {
            let op = Op::Create {
                id: FileId(1000 + number),
                parent: FileId::ROOT,
                name: format!("folder {number}"),
                kind: Kind::Folder,
            };
            (op, Vec::new())
        })
        .collect();
    device(&process, "ada")
        .sync(1, Cursor::START, &batch)
        .unwrap();

    let cookie = login(&process, "ada");
    let time = |first_id: u128, name: &str, expected: u16| {
        let start = Instant::now();
        for number in 0..10 {
            let place = place(first_id + number, &format!("{name} {number}"));
            let headers = [APP, ("cookie", &*cookie), ("cloud-file", &*place)];
            let answer = ask(&process, "POST /web/upload", &headers, b"bytes");
            assert_eq!(answer.status, expected);
        }
        start.elapsed()
    };
    let free = time(20, "file", 200);
    let taken = time(40, "folder", 409);
    assert!(taken < free * 5, "{taken:?}, but {free:?} if it is free");
}

/// A name from macOS or Windows can have up to three times as many bytes as Linux allows.
#[test]
fn a_name_that_is_too_long_for_a_device_is_refused() {
    let folder = empty_folder("long-name");
    create_account(&folder, "ada");
    let process = Process::start(&folder);
    let cookie = login(&process, "ada");
    for (id, name, expected) in [(20, "ü".repeat(128), 400), (21, "a".repeat(255), 200)] {
        let place = json!({ "id": format!("{id:032x}"), "parent": ROOT, "name": name });
        // Only ASCII, as the app sends it.
        let place = place.to_string().replace('ü', "\\u00fc");
        let headers = [APP, ("cookie", &*cookie), ("cloud-file", &*place)];
        let answer = ask(&process, "POST /web/upload", &headers, b"bytes");
        assert_eq!(answer.status, expected);
    }
}

/// Everybody can send a login, on many connections at once.
#[test]
fn a_stranger_gets_little_memory_and_little_time() {
    let folder = empty_folder("strangers");
    create_account(&folder, "ada");
    let process = Process::start(&folder);
    let start = |len: usize| {
        let mut stream = TcpStream::connect(&process.address).unwrap();
        let head = format!(
            "POST /web/login HTTP/1.1\r\nHost: cloud\r\nSec-Fetch-Site: same-origin\r\n\
             Content-Type: application/json\r\nContent-Length: {len}\r\n\r\n{{"
        );
        stream.write_all(head.as_bytes()).unwrap();
        let patience = Some(Duration::from_secs(45));
        stream.set_read_timeout(patience).unwrap();
        stream
    };
    let silent = start(100);
    let mut greedy = start(1_000_000);
    greedy.write_all(&[b' '; 100_000]).unwrap();
    for (mut stream, expected) in [(greedy, b"HTTP/1.1 413"), (silent, b"HTTP/1.1 408")] {
        let mut start = [0; 12];
        let answer = stream.read_exact(&mut start);
        answer.expect("the server waits for the rest for ever");
        assert_eq!(&start, expected);
    }
}

#[test]
fn uploads_at_the_same_time_are_one_file_for_each_name() {
    let folder = empty_folder("at-once");
    create_account(&folder, "ada");
    let process = Process::start(&folder);
    let cookie = login(&process, "ada");
    let len = 1_000_000;
    let upload = &|id: u128, name: &str, bytes: &[u8]| {
        let place = place(id, name);
        let headers = [APP, ("cookie", &*cookie), ("cloud-file", &*place)];
        ask(&process, "POST /web/upload", &headers, bytes).status
    };
    let (same_name, same_bytes) = thread::scope(|scope| {
        let same_name: Vec<_> = (20..28)
            .map(|id| scope.spawn(move || (id, upload(id, "file", &some_bytes(id, len)))))
            .collect();
        let same_bytes: Vec<_> = (30..38)
            .map(|id| scope.spawn(move || upload(id, &id.to_string(), &some_bytes(1, len))))
            .collect();
        let same_name = same_name.into_iter().map(|thread| thread.join().unwrap());
        let same_name: Vec<(u128, u16)> = same_name.collect();
        let same_bytes = same_bytes.into_iter().map(|thread| thread.join().unwrap());
        (same_name, same_bytes.collect::<Vec<u16>>())
    });
    assert_eq!(same_bytes, [200; 8]);
    let won = same_name.iter().filter(|(_, status)| *status == 200);
    let won: Vec<u128> = won.map(|(id, _)| *id).collect();
    assert_eq!(won.len(), 1, "{same_name:?}");
    let lost = same_name.iter().filter(|(_, status)| *status == 409);
    assert_eq!(lost.count(), 7, "{same_name:?}");
    let what = format!("GET /web/file/{:032x}", won[0]);
    let answer = ask(&process, &what, &[APP, ("cookie", &cookie)], b"");
    assert!(answer.body.unwrap() == some_bytes(won[0], len));
    let journal = device(&process, "ada")
        .sync(1, Cursor::START, &Vec::new())
        .unwrap();
    assert_eq!(journal.len(), 9);
}

/// `kill -9` while browsers upload: what the server confirmed is there, and nothing is there by half.
#[test]
fn what_a_browser_was_told_survives_a_kill() {
    let folder = empty_folder("killed-uploads");
    create_account(&folder, "ada");
    let len = 600_000;
    let mut process = Process::start(&folder);
    let cookie = &login(&process, "ada");
    let try_upload = &|address: &str, id: u128| -> io::Result<Vec<u8>> {
        let place = place(id, &id.to_string());
        let mut stream = start_upload(address, cookie, &place, len)?;
        stream.write_all(&some_bytes(id, len))?;
        let mut answer = Vec::new();
        stream.read_to_end(&mut answer)?;
        Ok(answer)
    };
    let mut confirmed = Vec::new();
    for round in 0..12 {
        let (address, done) = (&process.address.clone(), &AtomicUsize::new(0));
        let new = thread::scope(|scope| {
            // Each browser goes on until the server is gone.
            let browsers: Vec<_> = (1..4)
                .map(|browser| {
                    scope.spawn(move || {
                        let mut confirmed = Vec::new();
                        for number in 0.. {
                            let id = browser * 100_000_000 + round * 1_000_000 + number;
                            match try_upload(address, id) {
                                Ok(answer) if !answer.is_empty() => {
                                    assert!(answer.starts_with(b"HTTP/1.1 200"));
                                }
                                _ => break,
                            }
                            confirmed.push(id);
                            done.fetch_add(1, Ordering::Relaxed);
                        }
                        confirmed
                    })
                })
                .collect();
            while done.load(Ordering::Relaxed) < 2 {
                assert!(browsers.iter().any(|browser| !browser.is_finished()));
                thread::sleep(Duration::from_millis(1));
            }
            // Another moment in every round.
            thread::sleep(Duration::from_millis(7 * round as u64));
            drop(process);
            let new = browsers
                .into_iter()
                .flat_map(|browser| browser.join().unwrap());
            new.collect::<Vec<u128>>()
        });
        confirmed.extend(new);

        process = Process::start(&folder);
        let headers = [APP, ("cookie", &**cookie)];
        let root = ask(&process, &format!("GET /web/folder/{ROOT}"), &headers, b"");
        let root: Value = serde_json::from_slice(&root.body.unwrap()).unwrap();
        let entries = root["entries"].as_array().unwrap().iter();
        let there: Vec<u128> = entries
            .map(|entry| entry["name"].as_str().unwrap().parse().unwrap())
            .collect();
        for id in &confirmed {
            assert!(there.contains(id), "{id} was confirmed and is not there");
        }
        for id in there.iter().filter(|id| **id / 1_000_000 % 100 == round) {
            let answer = ask(&process, &format!("GET /web/file/{id:032x}"), &headers, b"");
            assert!(answer.body.unwrap() == some_bytes(*id, len), "{id}");
        }
    }
}

fn count_chunks(account: &Path) -> usize {
    let folders = (0..=u8::MAX).map(|start| account.join(format!("{start:02x}")));
    let counts = folders.map(|folder| fs::read_dir(folder).map_or(0, Iterator::count));
    counts.sum()
}

/// As if the disk got full in the middle.
#[test]
fn an_upload_that_cannot_be_stored_is_no_file() {
    let folder = empty_folder("no-space");
    create_account(&folder, "ada");
    let process = Process::start(&folder);
    let cookie = login(&process, "ada");
    let bytes = some_bytes(20, 12_000_000);
    let place = place(20, "large");
    let stream = start_upload(&process.address, &cookie, &place, bytes.len());
    let mut stream = stream.unwrap();
    let (first, second) = bytes.split_at(8_000_000);
    stream.write_all(first).unwrap();
    // Until the first chunk has its place. Then there is none for the others.
    let account = account(&folder);
    while count_chunks(&account) == 0 {
        thread::sleep(Duration::from_millis(1));
    }
    let unfinished = account.join("unfinished");
    while fs::remove_dir_all(&unfinished).is_err() {}
    // The server may hang up before it has everything.
    let _ = stream.write_all(second);
    let mut answer = Vec::new();
    let _ = stream.read_to_end(&mut answer);
    assert!(!answer.starts_with(b"HTTP/1.1 200"));
    let headers = [APP, ("cookie", &*cookie), ("cloud-file", &*place)];
    let what = format!("GET /web/file/{:032x}", 20);
    assert_eq!(ask(&process, &what, &headers[..2], b"").status, 404);

    // With space again, the second try is complete.
    fs::create_dir(&unfinished).unwrap();
    let answer = ask(&process, "POST /web/upload", &headers, &bytes);
    assert_eq!(answer.status, 200);
    let answer = ask(&process, &what, &headers[..2], b"");
    assert!(answer.body.unwrap() == bytes);
}
