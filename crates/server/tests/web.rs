//! What a browser gets from the real program. It says itself where a request comes from, in
//! `Sec-Fetch-Site`, so here the tests do.

mod common;
#[path = "common/cursor.rs"]
mod cursor;

use std::{
    collections::BTreeMap,
    fs,
    io::{self, Read, Write},
    iter,
    net::TcpStream,
    path::{Path, PathBuf},
    process::Command,
    sync::{
        Barrier,
        atomic::{AtomicUsize, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant, SystemTime},
};

use blake3::Hash;
use client::Remote;
use common::{PASSWORD, Process, create_account, empty_folder};
use cursor::cursor_after;
use engine::{Content, FileId, Kind, Op, Tree};
use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};
use protocol::{Batch, Cursor, Refusal, Token};
use serde_json::{Value, json};
use ureq::{Agent, http::Request};

const WEB: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../web");

/// Stands for the token in `recorded.json`, because every login gives another one.
const TOKEN: &str = "7777777777777777777777777777777777777777777777777777777777777777";

/// Stands for what the journal was like, and for every time.
const SEEN: &str = "0-7777777777777777777777777777777777777777777777777777777777777777";
const CHANGED: i64 = 1_766_880_000;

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

/// Whom the window is for that asks.
const ADA: (&str, &str) = ("lagune-account", "ada");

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

/// Replaces what is different every time.
fn settle(value: &mut Value) {
    match value {
        Value::Array(values) => values.iter_mut().for_each(settle),
        Value::Object(values) => {
            for (name, value) in values {
                match &**name {
                    "seen" | "deletion" => *value = SEEN.into(),
                    "changed" if value.is_number() => *value = CHANGED.into(),
                    _ => settle(value),
                }
            }
        }
        _ => {}
    }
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
        for different in ["date", "etag", "content-length", "transfer-encoding"] {
            answer.headers.remove(different);
        }
        let mut real_answer = json!({ "status": answer.status, "headers": answer.headers });
        let bytes = answer.body.unwrap();
        if let Some(file) = exchange["answer"]["file"].as_str() {
            assert!(bytes == page(file), "{file}");
            real_answer["file"] = file.into();
        } else if let Ok(mut json) = serde_json::from_slice::<Value>(&bytes)
            && json.is_object()
        {
            settle(&mut json);
            real_answer["text"] = json.to_string().into();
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
    // On this computer, browsers say less, see `a_browser_on_this_computer_needs_no_tls`.
    let host = ("host", "folder.example");
    let asks = [
        &format!("GET /web/folder/{ROOT}"),
        "GET /web/folders",
        &file,
        "POST /web/upload",
        "POST /web/create",
        "POST /web/move",
        "POST /web/delete",
        "POST /web/restore",
        "POST /web/undelete",
        &format!("GET /web/versions/{:032x}", 4),
        "GET /web/deleted",
        "GET /web/recent",
        "GET /web/search?q=e",
        "GET /web/devices",
        "GET /web/browsers",
        "POST /web/browsers/out",
        "POST /web/devices/out",
        "POST /web/password",
        "GET /web/shares",
        "POST /web/share",
        "POST /web/share/end",
        "POST /web/second-factor",
        "POST /web/second-factor/on",
        "POST /web/second-factor/codes",
        "POST /web/second-factor/off",
        "POST /web/logout",
        // Or a page of somebody else could sign in as them, and get what is uploaded then.
        "POST /web/login",
    ];
    for from in [None, Some("none"), Some("same-site"), Some("cross-site")] {
        for what in asks {
            let mut headers = vec![host, ("cookie", &*cookie), ("lagune-file", &*place), ADA];
            headers.extend(from.map(|from| ("sec-fetch-site", from)));
            let answer = ask(&process, what, &headers, b"");
            assert_eq!(answer.status, 403, "{what} {from:?}");
            assert!(!answer.headers.contains_key("access-control-allow-origin"));
        }
    }
    // An old browser does not say this, and only names the page. That is not enough, even if it is ours.
    let headers = [
        host,
        ("cookie", &*cookie),
        ("origin", "http://folder.example"),
    ];
    assert_eq!(ask(&process, "POST /web/logout", &headers, b"").status, 403);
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
        &[APP, ("cookie", &cookie), ADA],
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
        let headers = [APP, ("cookie", &*cookie), ("lagune-file", &*place), ADA];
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
        let headers = [APP, ("cookie", &*cookie), ("lagune-file", &*place), ADA];
        ask(&process, "POST /web/upload", &headers, bytes).status
    };
    // The browser sends the same request again, then its user chooses the file again.
    for id in [20, 20, 21] {
        assert_eq!(upload(id, b"bytes"), 200);
    }
    assert_eq!(upload(22, b"other bytes"), 409);
    // The same id for something else is no second try.
    let place = place(20, "other");
    let headers = [APP, ("cookie", &*cookie), ("lagune-file", &*place), ADA];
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
             Cookie: {cookie}\r\nLagune-Account: ada\r\nLagune-File: {place}\r\n{body}"
        );
        stream.write_all(request.as_bytes()).unwrap();
        stream.shutdown(std::net::Shutdown::Write).unwrap();
        let mut answer = Vec::new();
        stream.read_to_end(&mut answer).unwrap();
        assert!(!answer.starts_with(b"HTTP/1.1 200"));
    }
    // This one has the same name, so it is refused if there is a half one.
    let headers = [APP, ("cookie", &*cookie), ("lagune-file", &*place), ADA];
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
                 Cookie: {cookie}\r\nLagune-Account: ada\r\nLagune-File: {}\r\nContent-Length: 5\r\n\r\nhalf",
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

    // Nor may silent ones keep the places of others for ever. Which of them got one is not certain.
    for upload in &uploads {
        upload.set_nonblocking(true).unwrap();
    }
    let start = Instant::now();
    let first = loop {
        let mut answered = uploads.iter_mut().filter(|it| it.peek(&mut [0]).is_ok());
        if let Some(upload) = answered.next() {
            break upload;
        }
        assert!(start.elapsed() < Duration::from_secs(100));
        thread::sleep(Duration::from_millis(100));
    };
    first.set_nonblocking(false).unwrap();
    let mut start = [0; 12];
    first.read_exact(&mut start).unwrap();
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
        "POST /web/upload HTTP/1.1\r\nHost: cloud\r\nSec-Fetch-Site: same-origin\r\nCookie: {cookie}\r\nLagune-Account: ada\r\n\
         Lagune-File: {}\r\nConnection: close\r\nContent-Length: 5\r\nExpect: 100-continue\r\n\r\n",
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
    let browser = browser.unwrap().0;
    laptop.sign_out(PASSWORD, Some(browser)).unwrap();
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
        "POST /web/upload HTTP/1.1\r\nHost: cloud\r\nSec-Fetch-Site: same-origin\r\nCookie: {cookie}\r\nLagune-Account: ada\r\n\
         Lagune-File: {place}\r\nConnection: close\r\nContent-Length: {len}\r\n\r\n"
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
        "GET /web/file/{:032x} HTTP/1.0\r\nSec-Fetch-Site: same-origin\r\nCookie: {cookie}\r\nLagune-Account: ada\r\n\r\n",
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
         Cookie: {cookie}\r\nLagune-Account: ada\r\nConnection: close\r\n\r\n",
        20
    );
    stream.write_all(request.as_bytes()).unwrap();
    let mut start = [0; 1000];
    stream.read_exact(&mut start).unwrap();
    assert!(start.starts_with(b"HTTP/1.1 200"));

    let devices = laptop.devices().unwrap();
    let browser = devices.iter().find(|(_, name)| name != "laptop");
    let browser = browser.unwrap().0;
    laptop.sign_out(PASSWORD, Some(browser)).unwrap();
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
    let browser = browser.unwrap().0;
    laptop.sign_out(PASSWORD, Some(browser)).unwrap();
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
        "POST /web/upload HTTP/1.1\r\nHost: cloud\r\nSec-Fetch-Site: same-origin\r\nCookie: {cookie}\r\nLagune-Account: ada\r\n\
         Lagune-File: {}\r\nConnection: close\r\nTransfer-Encoding: chunked\r\n\
         Expect: 100-continue\r\n\r\n",
        place(20, "empty")
    );
    stream.write_all(head.as_bytes()).unwrap();
    let mut started = [0; 25];
    stream.read_exact(&mut started).unwrap();
    assert!(started.starts_with(b"HTTP/1.1 100"));

    let devices = laptop.devices().unwrap();
    let browser = devices.iter().find(|(_, name)| name != "laptop");
    let browser = browser.unwrap().0;
    laptop.sign_out(PASSWORD, Some(browser)).unwrap();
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
            let headers = [APP, ("cookie", &*cookie), ("lagune-file", &*place), ADA];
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
        let headers = [APP, ("cookie", &*cookie), ("lagune-file", &*place), ADA];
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
    // It fails if the server has refused it and hung up already.
    let _ = greedy.write_all(&[b' '; 100_000]);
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
        let headers = [APP, ("cookie", &*cookie), ("lagune-file", &*place), ADA];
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
    let headers = [APP, ("cookie", &*cookie), ("lagune-file", &*place), ADA];
    let what = format!("GET /web/file/{:032x}", 20);
    assert_eq!(ask(&process, &what, &headers[..2], b"").status, 404);

    // With space again, the second try is complete.
    fs::create_dir(&unfinished).unwrap();
    let answer = ask(&process, "POST /web/upload", &headers, &bytes);
    assert_eq!(answer.status, 200);
    let answer = ask(&process, &what, &headers[..2], b"");
    assert!(answer.body.unwrap() == bytes);
}

/// A browser that is logged in.
struct Browser<'a> {
    process: &'a Process,
    cookie: String,
    /// As it is sent.
    account: String,
}

impl<'a> Browser<'a> {
    fn new(process: &'a Process, name: &str) -> Self {
        let cookie = login(process, name);
        let account = utf8_percent_encode(name, NON_ALPHANUMERIC).to_string();
        Self {
            process,
            cookie,
            account,
        }
    }

    fn get(&self, path: &str) -> Answer {
        let headers = [
            APP,
            ("cookie", &*self.cookie),
            ("lagune-account", &*self.account),
        ];
        ask(self.process, &format!("GET /web/{path}"), &headers, b"")
    }

    fn json(&self, path: &str) -> Value {
        let answer = self.get(path);
        assert_eq!(answer.status, 200, "{path}");
        serde_json::from_slice(&answer.body.unwrap()).unwrap()
    }

    fn folder(&self, id: u128) -> Value {
        self.json(&format!("folder/{id:032x}"))
    }

    /// What its user sees when they look at any folder now.
    fn seen(&self) -> Value {
        self.folder(0)["seen"].clone()
    }

    fn bytes(&self, path: &str) -> Vec<u8> {
        let answer = self.get(path);
        assert_eq!(answer.status, 200, "{path}");
        answer.body.unwrap()
    }

    /// The status, and why.
    fn post(&self, path: &str, body: &Value) -> (u16, String) {
        let (status, answer) = self.ask(path, body);
        (status, answer["error"].as_str().unwrap_or_default().into())
    }

    /// The status, and all that it says.
    fn ask(&self, path: &str, body: &Value) -> (u16, Value) {
        let headers = [
            APP,
            ("cookie", &*self.cookie),
            ("lagune-account", &*self.account),
            ("content-type", "application/json"),
        ];
        let body = body.to_string();
        let ask = ask(
            self.process,
            &format!("POST /web/{path}"),
            &headers,
            body.as_bytes(),
        );
        let answer = serde_json::from_slice(&ask.body.unwrap());
        (ask.status, answer.unwrap_or_default())
    }

    fn upload(&self, place: &Value, bytes: &[u8]) -> (u16, String) {
        let place = place.to_string();
        let headers = [
            APP,
            ("cookie", &*self.cookie),
            ("lagune-account", &*self.account),
            ("lagune-file", &*place),
        ];
        outcome(ask(self.process, "POST /web/upload", &headers, bytes))
    }
}

/// A file that a browser sends in parts.
struct Parts<'a> {
    browser: &'a Browser<'a>,
    upload: u128,
    place: Value,
    size: usize,
}

impl Parts<'_> {
    fn head(&self, start: usize) -> String {
        let upload = format!("{:032x}", self.upload);
        json!({ "upload": upload, "start": start, "size": self.size }).to_string()
    }

    /// Where the next one begins, or why there is none.
    fn send(&self, start: usize, bytes: &[u8]) -> Result<usize, (u16, String)> {
        let (place, part) = (self.place.to_string(), self.head(start));
        let headers = [
            APP,
            ("cookie", &*self.browser.cookie),
            ("lagune-account", &*self.browser.account),
            ("lagune-file", &*place),
            ("lagune-part", &*part),
        ];
        let answer = ask(self.browser.process, "POST /web/part", &headers, bytes);
        if answer.status != 200 {
            return Err(outcome(answer));
        }
        let answer: Value = serde_json::from_slice(&answer.body.unwrap()).unwrap();
        Ok(answer["arrived"].as_u64().unwrap().try_into().unwrap())
    }

    /// Everything from `start` on.
    fn send_rest(&self, mut start: usize, bytes: &[u8]) {
        while start < bytes.len() {
            let end = bytes.len().min(start + PART);
            let next = self.send(start, &bytes[start..end]).unwrap();
            assert!(next > start);
            start = next;
        }
    }

    /// Only the head of a part, and the beginning of it, of which something is stored when this returns.
    fn begin(&self, account: &Path, start: usize, len: usize, bytes: &[u8]) -> TcpStream {
        let before = count_chunks(account);
        let mut stream = TcpStream::connect(&self.browser.process.address).unwrap();
        let head = format!(
            "POST /web/part HTTP/1.1\r\nHost: cloud\r\nSec-Fetch-Site: same-origin\r\n\
             Cookie: {}\r\nLagune-Account: {}\r\nLagune-File: {}\r\nLagune-Part: {}\r\n\
             Connection: close\r\nContent-Length: {len}\r\n\r\n",
            self.browser.cookie,
            self.browser.account,
            self.place,
            self.head(start),
        );
        stream.write_all(head.as_bytes()).unwrap();
        stream.write_all(bytes).unwrap();
        while count_chunks(account) == before {
            thread::sleep(Duration::from_millis(1));
        }
        stream
    }
}

/// In bytes. More than two of the largest chunks.
const PART: usize = 9_000_000;

fn outcome(answer: Answer) -> (u16, String) {
    let body: Value = serde_json::from_slice(&answer.body.unwrap()).unwrap_or_default();
    let why = body["error"].as_str().unwrap_or_default();
    (answer.status, why.into())
}

fn done() -> (u16, String) {
    (200, String::new())
}

fn refused(status: u16, why: &str) -> (u16, String) {
    (status, why.into())
}

fn at(id: u128, parent: u128, name: &str) -> Value {
    json!({ "id": format!("{id:032x}"), "parent": format!("{parent:032x}"), "name": name })
}

fn after(seen: &Value, id: u128) -> Value {
    json!({ "id": format!("{id:032x}"), "seen": seen })
}

fn move_to(seen: &Value, id: u128, parent: u128, name: &str) -> Value {
    let mut place = at(id, parent, name);
    place["seen"] = seen.clone();
    place
}

/// A device that has seen everything before it changes something.
struct Laptop {
    remote: Remote,
    token: Token,
    number: i64,
    cursor: Cursor,
    journal: Vec<(i64, Op)>,
}

impl Laptop {
    fn new(process: &Process, name: &str) -> Self {
        let (_, token) = client::login(&process.url(), name, PASSWORD, "laptop").unwrap();
        Self {
            remote: Remote::new(&process.url(), &token),
            token,
            number: 0,
            cursor: Cursor::START,
            journal: Vec::new(),
        }
    }

    /// Whether the server took the batch, because this device had seen everything.
    fn sync(&mut self, batch: &Batch) -> Result<bool, client::Error> {
        self.number += 1;
        let entries = self.remote.sync(self.number, self.cursor, batch)?;
        self.cursor = cursor_after(self.cursor, &entries);
        let taken = !batch.is_empty()
            && entries
                .iter()
                .map(|(_, op)| op)
                .eq(batch.iter().map(|(op, _)| op));
        self.journal.extend(entries);
        Ok(taken)
    }

    fn put(&mut self, bytes: &[u8]) {
        self.remote.put(bytes).unwrap();
    }

    fn change(&mut self, batch: &Batch) {
        self.sync(&Batch::new()).unwrap();
        assert!(self.sync(batch).unwrap());
    }

    /// Everything that ever happened.
    fn journal(&mut self) -> &[(i64, Op)] {
        self.sync(&Batch::new()).unwrap();
        &self.journal
    }

    /// Fails if the journal has something that is not possible.
    fn tree(&mut self) -> Tree {
        let mut tree = Tree::default();
        for (_, op) in self.journal() {
            tree.apply(op).unwrap();
        }
        tree
    }
}

fn new_folder(id: u128, parent: u128, name: &str) -> (Op, Vec<Hash>) {
    let op = Op::Create {
        id: FileId(id),
        parent: FileId(parent),
        name: name.into(),
        kind: Kind::Folder,
    };
    (op, Vec::new())
}

fn edit(id: u128, bytes: &[u8]) -> (Op, Vec<Hash>) {
    let hash = blake3::hash(bytes);
    let op = Op::Edit {
        id: FileId(id),
        content: Content(hash.into()),
    };
    (op, vec![hash])
}

fn place_op(id: u128, parent: u128, name: &str) -> (Op, Vec<Hash>) {
    let op = Op::Move {
        id: FileId(id),
        parent: FileId(parent),
        name: name.into(),
    };
    (op, Vec::new())
}

#[test]
fn a_browser_makes_folders_and_moves_and_deletes() {
    let folder = empty_folder("folders");
    create_account(&folder, "ada");
    let process = Process::start(&folder);
    let browser = Browser::new(&process, "ada");
    let mut laptop = Laptop::new(&process, "ada");

    // The second one is after a lost answer. Another folder with the same name is something else.
    for _ in 0..2 {
        assert_eq!(browser.post("create", &at(1, 0, "a")), done());
    }
    assert_eq!(
        browser.post("create", &at(2, 0, "a")),
        refused(409, "taken")
    );
    assert_eq!(
        browser.post("create", &at(1, 0, "b")),
        refused(409, "taken")
    );
    assert_eq!(browser.post("create", &at(2, 1, "b")), done());
    assert_eq!(browser.upload(&at(3, 2, "file"), b"bytes"), done());
    assert_eq!(browser.upload(&at(4, 1, "file"), b"others"), done());
    assert_eq!(laptop.journal().len(), 4);

    // Nothing of this does anything.
    let seen = &browser.seen();
    let too_long = "a".repeat(256);
    for name in ["", ".", "..", "a/b", ".git", &too_long] {
        assert_eq!(
            browser.post("create", &at(5, 1, name)),
            refused(400, "name")
        );
        let ask = move_to(seen, 3, 1, name);
        assert_eq!(browser.post("move", &ask), refused(400, "name"), "{name}");
    }
    assert_eq!(
        browser.post("create", &at(5, 0, ".cloud-unfinished")).0,
        400
    );
    for (id, parent, name, expected) in [
        (3, 1, "file", refused(409, "taken")),
        (1, 2, "new", refused(400, "itself")),
        (1, 1, "new", refused(400, "itself")),
        (9, 0, "new", refused(404, "")),
        (0, 1, "new", refused(404, "")),
        (3, 9, "new", refused(404, "")),
        (3, 4, "new", refused(404, "")),
    ] {
        let ask = move_to(seen, id, parent, name);
        assert_eq!(browser.post("move", &ask), expected, "{id} to {parent}");
    }
    for id in [0, 9] {
        assert_eq!(browser.post("delete", &after(seen, id)), refused(404, ""));
    }
    assert_eq!(browser.post("create", &at(5, 9, "c")), refused(404, ""));
    assert_eq!(laptop.journal().len(), 4);

    // Twice each, with what was seen before.
    for _ in 0..2 {
        let ask = move_to(seen, 3, 0, "renamed");
        assert_eq!(browser.post("move", &ask), done());
    }
    assert_eq!(laptop.journal().len(), 5);
    let listed = browser.folder(0);
    let names = listed["entries"].as_array().unwrap().iter();
    let names: Vec<_> = names.map(|entry| entry["name"].as_str().unwrap()).collect();
    assert_eq!(names, ["a", "renamed"]);
    for _ in 0..2 {
        assert_eq!(browser.post("delete", &after(seen, 1)), done());
    }
    let tree = laptop.tree();
    assert_eq!(tree.iter().map(|(id, _)| id.0).collect::<Vec<_>>(), [3]);
    // `file`, `b` and `a`, and nothing twice.
    assert_eq!(laptop.journal().len(), 8);
    assert_eq!(browser.bytes(&format!("file/{:032x}", 3)), b"bytes");
}

/// Whatever another device has done after somebody has looked must not be undone by them.
#[test]
fn what_nobody_has_seen_in_the_browser_stays() {
    let folder = empty_folder("unseen");
    create_account(&folder, "ada");
    let process = Process::start(&folder);
    let browser = Browser::new(&process, "ada");
    let mut laptop = Laptop::new(&process, "ada");
    laptop.put(b"old");
    laptop.put(b"new");
    laptop.change(&vec![
        new_folder(1, 0, "folder"),
        new_folder(2, 1, "inside"),
        file(3, 2, "file", b"old"),
        file(4, 0, "elsewhere", b"old"),
        new_folder(5, 0, "place"),
    ]);

    let changes = [
        ("edited", edit(3, b"new")),
        ("renamed", place_op(3, 2, "renamed")),
        ("added", file(6, 2, "added", b"new")),
        ("moved in", place_op(4, 1, "elsewhere")),
        ("a folder renamed", place_op(2, 1, "other")),
    ];
    for (what, change) in changes {
        let seen = &browser.seen();
        laptop.change(&vec![change]);
        let len = laptop.journal().len();
        let delete = after(seen, 1);
        assert_eq!(
            browser.post("delete", &delete),
            refused(409, "changed"),
            "{what}"
        );
        assert_eq!(laptop.journal().len(), len, "{what}");
    }

    // The file itself, which was only changed and is where it was.
    let seen = &browser.seen();
    laptop.change(&vec![edit(3, b"old")]);
    let len = laptop.journal().len();
    let ask = move_to(seen, 3, 5, "moved");
    assert_eq!(browser.post("move", &ask), refused(409, "changed"));
    assert_eq!(
        browser.post("delete", &after(seen, 3)),
        refused(409, "changed")
    );
    let version = browser.upload(&after(seen, 3), b"from the browser");
    assert_eq!(version, refused(409, "changed"));
    // What nobody can have seen, for example from before the server was restored from a backup.
    let end = seen.as_str().unwrap().split_once('-').unwrap().0;
    let foreign = json!(format!("{end}-{}", "7".repeat(64)));
    let future = json!(format!("1000-{}", "7".repeat(64)));
    for seen in [&foreign, &future, &json!(""), &json!("-1-0")] {
        let answer = browser.post("delete", &after(seen, 1));
        assert_eq!(answer, refused(409, "changed"), "{seen}");
    }
    assert_eq!(laptop.journal().len(), len);

    // What happened elsewhere is no reason, and after another look everything is possible.
    let seen = &browser.seen();
    laptop.change(&vec![new_folder(7, 0, "not in there")]);
    assert_eq!(browser.upload(&after(seen, 3), b"from the browser"), done());
    // Its own changes are none that it has not seen.
    assert_eq!(browser.post("move", &move_to(seen, 3, 1, "moved")), done());
    assert_eq!(browser.post("delete", &after(seen, 1)), done());
    // But those of another browser are.
    let other = Browser::new(&process, "ada");
    assert_eq!(
        other.post("move", &move_to(&other.seen(), 5, 0, "mine")),
        done()
    );
    assert_eq!(
        browser.post("delete", &after(seen, 5)),
        refused(409, "changed")
    );
    laptop.tree();
}

#[test]
fn a_file_has_versions_and_comes_back() {
    let folder = empty_folder("versions");
    create_account(&folder, "ada");
    let process = Process::start(&folder);
    let browser = Browser::new(&process, "ada");
    let mut laptop = Laptop::new(&process, "ada");
    let start = now();
    laptop.put(b"first");
    laptop.change(&vec![
        new_folder(1, 0, "folder"),
        file(2, 1, "file", b"first"),
    ]);
    // The same bytes again are no version, whatever was seen.
    let before = &json!(format!("0-{}", "0".repeat(64)));
    assert_eq!(browser.upload(&after(before, 2), b"first"), done());
    for _ in 0..2 {
        let seen = &browser.seen();
        assert_eq!(browser.upload(&after(seen, 2), b"the second"), done());
    }
    assert_eq!(laptop.journal().len(), 3);
    for id in [1, 9] {
        let answer = browser.upload(&after(&browser.seen(), id), b"no file");
        assert_eq!(answer, refused(404, ""));
    }

    let entry = |folder: &Value| {
        let file = &folder["entries"][0];
        assert_eq!(file["name"], "file");
        let changed = file["changed"].as_i64().unwrap();
        assert!((start..=now()).contains(&changed), "{changed}");
        file["size"].clone()
    };
    let listed = browser.folder(1);
    assert_eq!(entry(&listed), 10);
    assert_eq!(listed["path"][0]["size"], Value::Null);

    let versions = browser.json(&format!("versions/{:032x}", 2));
    assert_eq!(versions["path"], "folder/file");
    let list = versions["versions"].as_array().unwrap();
    let list: Vec<_> = list
        .iter()
        .map(|it| {
            assert!((start..=now()).contains(&it["changed"].as_i64().unwrap()));
            json!([it["version"], it["size"], it["device"], it["current"]])
        })
        .collect();
    assert_eq!(
        list,
        [
            json!([3, 10, BROWSER, true]),
            json!([2, 5, "laptop", false])
        ]
    );
    assert_eq!(
        browser.bytes(&format!("file/{:032x}?version=2", 2)),
        b"first"
    );
    assert_eq!(browser.bytes(&format!("file/{:032x}", 2)), b"the second");
    // The first is a folder, the second is nothing.
    for (version, status) in [("1", 404), ("9", 404), ("-1", 404), ("x", 400), ("", 400)] {
        let answer = browser.get(&format!("file/{:032x}?version={version}", 2));
        assert_eq!(answer.status, status, "{version}");
    }
    for id in [0, 1, 9] {
        assert_eq!(browser.get(&format!("versions/{id:032x}")).status, 404);
    }

    let seen = &versions["seen"];
    let restore = |path: &str, version: i64| {
        let ask = json!({ "path": path, "version": version, "seen": seen });
        browser.post("restore", &ask)
    };
    // Twice, because the first answer may have been lost.
    for _ in 0..2 {
        assert_eq!(restore("folder/file", 2), done());
        assert_eq!(browser.bytes(&format!("file/{:032x}", 2)), b"first");
    }
    assert_eq!(laptop.journal().len(), 4);
    assert_eq!(restore("folder/file", 9), refused(404, ""));
    assert_eq!(restore("other", 2), refused(404, ""));

    assert_eq!(browser.json("deleted")["files"], json!([]));
}

/// Nothing is replaced that its user has not seen, and nothing else is in the way.
#[test]
fn a_restore_says_what_is_in_its_way() {
    let folder = empty_folder("restore");
    create_account(&folder, "ada");
    let process = Process::start(&folder);
    let browser = Browser::new(&process, "ada");
    let mut laptop = Laptop::new(&process, "ada");
    laptop.put(b"old");
    laptop.put(b"new");
    laptop.change(&vec![file(1, 0, "a", b"old"), edit(1, b"new")]);
    let restore = |version: i64, seen: &Value| {
        let ask = json!({ "path": "a", "version": version, "seen": seen });
        browser.post("restore", &ask)
    };
    let look = |id: u128| browser.json(&format!("versions/{id:032x}"))["seen"].clone();
    let first = &look(1);
    // The second time the answer to the first one was lost.
    assert_eq!(restore(1, first), done());
    assert_eq!(restore(1, first), done());
    assert_eq!(laptop.journal().len(), 3);
    // A restoration is by nobody in particular, so it could be from another browser.
    assert_eq!(restore(2, first), refused(409, "changed"));
    assert_eq!(restore(2, &look(1)), done());
    // What this browser did itself is nothing new to its user.
    let seen = &look(1);
    assert_eq!(browser.upload(&after(seen, 1), b"mine"), done());
    assert_eq!(restore(1, seen), done());
    assert_eq!(laptop.journal().len(), 6);

    // Nothing is there any more, so nothing is replaced.
    laptop.change(&vec![(Op::Delete { id: FileId(1) }, Vec::new())]);
    assert_eq!(restore(2, first), done());
    let id = laptop.tree().at(FileId::ROOT, "a").unwrap();
    assert_ne!(id, FileId(1));
    laptop.change(&vec![
        (Op::Delete { id }, Vec::new()),
        new_folder(2, 0, "a"),
    ]);
    assert_eq!(restore(2, &browser.seen()), refused(409, "taken"));

    let nonsense = json!("9-0");
    assert_eq!(restore(2, &nonsense), refused(409, "changed"));
    let without = json!({ "path": "a", "version": 2 });
    assert_eq!(browser.post("restore", &without).0, 422);
}

/// Whoever sends a large file over a slow line would hear it hours later.
#[test]
fn an_upload_in_vain_is_refused_before_its_bytes_come() {
    let folder = empty_folder("in-vain");
    create_account(&folder, "ada");
    let process = Process::start(&folder);
    let browser = Browser::new(&process, "ada");
    assert_eq!(browser.post("create", &at(1, 0, "folder")), done());
    assert_eq!(browser.upload(&at(2, 0, "taken"), b"bytes"), done());
    let start = |place: &Value, len| {
        let place = place.to_string();
        let stream = start_upload(&process.address, &browser.cookie, &place, len).unwrap();
        let patience = Some(Duration::from_secs(20));
        stream.set_read_timeout(patience).unwrap();
        stream
    };
    let status = |mut stream: TcpStream| {
        let mut start = [0; 12];
        stream.read_exact(&mut start).unwrap();
        String::from_utf8(start.into()).unwrap()
    };
    for (place, expected) in [
        (at(9, 0, "taken"), "HTTP/1.1 409"),
        (at(9, 0, "folder"), "HTTP/1.1 409"),
        (at(2, 1, "id is taken"), "HTTP/1.1 409"),
        (at(9, 0, ".git"), "HTTP/1.1 400"),
        (at(9, 8, "in no folder"), "HTTP/1.1 404"),
        (after(&browser.seen(), 8), "HTTP/1.1 404"),
    ] {
        assert_eq!(status(start(&place, 1_000_000_000)), expected, "{place}");
    }
    // Some browsers send all of it before they look.
    let large = vec![0; 20_000_000];
    assert_eq!(
        browser.upload(&at(9, 0, "taken"), &large),
        refused(409, "taken")
    );
    // With as many bytes it can be the same file, and then it is no error.
    for (bytes, expected) in [(b"bytes", "HTTP/1.1 200"), (b"other", "HTTP/1.1 409")] {
        let mut stream = start(&at(9, 0, "taken"), 5);
        stream.write_all(bytes).unwrap();
        assert_eq!(status(stream), expected);
    }
}

/// So the browser never asks without TLS again. On this computer there is none.
#[test]
fn only_a_visitor_with_tls_is_told_to_keep_it() {
    let folder = empty_folder("tls");
    let process = Process::start(&folder);
    for what in ["GET /", "GET /app", "GET /web/deleted"] {
        let answer = |proxy| ask(&process, what, &[APP, ("x-forwarded-proto", proxy)], b"");
        let header = "strict-transport-security";
        assert_eq!(answer("https").headers[header], "max-age=31536000");
        assert!(!answer("http").headers.contains_key(header));
    }
}

/// A list with every path would need more memory than the server has. But nobody may take it for all.
#[test]
fn a_list_says_what_it_leaves_out() {
    let folder = empty_folder("deep");
    create_account(&folder, "ada");
    let process = Process::start(&folder);
    let browser = Browser::new(&process, "ada");
    let mut laptop = Laptop::new(&process, "ada");
    laptop.put(b"bytes");
    let name = "d".repeat(255);
    let mut batch = Batch::new();
    for level in 1..=30 {
        batch.push(new_folder(level, level - 1, &name));
        batch.push(file(100 + level, level, "file", b"bytes"));
    }
    laptop.change(&batch);
    for (what, list) in [("recent", "files"), ("search?q=file", "found")] {
        let answer = browser.json(what);
        let found = answer[list].as_array().unwrap();
        assert_eq!(found.len(), 30);
        for file in found {
            let level = u128::from_str_radix(file["parent"].as_str().unwrap(), 16).unwrap();
            let path = file["path"].as_str().unwrap();
            let whole = format!("{}file", format!("{name}/").repeat(level as usize));
            if level <= 15 {
                assert_eq!((path, file.get("cut")), (&*whole, None));
            } else {
                assert_eq!(file["cut"], true);
                let end = path.strip_prefix("…/").unwrap();
                assert!(end.len() <= 4096 && whole.ends_with(&format!("/{end}")));
            }
        }
    }
    assert_eq!(browser.json("deleted").get("left_out"), None);
    assert_eq!(browser.post("delete", &after(&browser.seen(), 1)), done());
    let deleted = browser.json("deleted");
    assert_eq!(deleted["files"].as_array().unwrap().len(), 15);
    assert_eq!(deleted["left_out"], 15);
    // A device gets all of them.
    assert_eq!(laptop.remote.deleted().unwrap().len(), 30);
}

/// Everybody would wait for it otherwise, each time somebody opens the folder above.
#[test]
fn too_many_files_are_not_counted() {
    let folder = empty_folder("count");
    create_account(&folder, "ada");
    let process = Process::start(&folder);
    let mut laptop = Laptop::new(&process, "ada");
    let mut batch = vec![new_folder(1, 0, "few"), new_folder(2, 0, "many")];
    batch.extend((0..200_001).map(|number| {
        let parent = if number < 10 { 1 } else { 2 };
        let (op, _) = file(10 + number, parent, &number.to_string(), b"");
        (op, Vec::new())
    }));
    laptop.change(&batch);
    let listed = Browser::new(&process, "ada").folder(0);
    assert_eq!(listed["entries"][0]["files"], 10);
    assert_eq!(listed["entries"][1]["name"], "many");
    assert_eq!(listed["entries"][1].get("files"), None);
}

/// What was deleted is in the list, with whoever did it, and can be brought back.
#[test]
fn deleted_files_come_back() {
    let folder = empty_folder("deleted");
    create_account(&folder, "ada");
    let process = Process::start(&folder);
    let browser = Browser::new(&process, "ada");
    let mut laptop = Laptop::new(&process, "ada");
    let start = now();
    laptop.put(b"bytes");
    laptop.change(&vec![
        new_folder(1, 0, "folder"),
        file(2, 1, "a", b"bytes"),
        file(3, 0, "b", b"bytes"),
    ]);
    let gone = vec![(Op::Delete { id: FileId(3) }, Vec::new())];
    laptop.change(&gone);
    assert_eq!(browser.post("delete", &after(&browser.seen(), 1)), done());

    let deleted = browser.json("deleted");
    let seen = &deleted["seen"];
    let files = deleted["files"].as_array().unwrap().iter();
    let files: Vec<_> = files
        .map(|it| {
            assert!((start..=now()).contains(&it["changed"].as_i64().unwrap()));
            json!([it["path"], it["version"], it["size"], it["device"]])
        })
        .collect();
    assert_eq!(
        files,
        [
            json!(["folder/a", 2, 5, BROWSER]),
            json!(["b", 3, 5, "laptop"])
        ]
    );

    let ask = json!({ "path": "folder/a", "version": 2, "seen": seen }).to_string();
    let headers = [
        APP,
        ("cookie", &*browser.cookie),
        ADA,
        ("content-type", "application/json"),
    ];
    let answer = ask_text(&process, "POST /web/restore", &headers, &ask);
    let id = answer["id"].as_str().unwrap();
    assert_eq!(browser.bytes(&format!("file/{id}")), b"bytes");
    let deleted = browser.json("deleted");
    assert_eq!(deleted["files"].as_array().unwrap().len(), 1);
    // `laptop` gets it like anything else from others.
    let tree = laptop.tree();
    assert_eq!(
        tree.names(FileId(u128::from_str_radix(id, 16).unwrap())),
        ["folder", "a"]
    );
}

/// What `POST /web/delete` says about the deletion of `id`.
fn delete(browser: &Browser, id: u128) -> Value {
    let (status, answer) = browser.ask("delete", &after(&browser.seen(), id));
    assert_eq!(status, 200, "{answer}");
    answer["deletion"].clone()
}

/// The folders in the list of what is gone: path, files, size, device.
fn deleted_folders(browser: &Browser) -> Vec<Value> {
    let deleted = browser.json("deleted");
    let folders = deleted["folders"].as_array().unwrap().iter();
    folders
        .map(|it| json!([it["path"], it["files"], it["size"], it["device"]]))
        .collect()
}

/// Every path, with the content if it is a file.
fn paths(tree: &Tree) -> BTreeMap<String, Kind> {
    tree.iter()
        .map(|(id, node)| (tree.names(id).join("/"), node.kind))
        .collect()
}

/// With what is empty, and where it is now. But without what was deleted before.
#[test]
fn a_deleted_folder_comes_back_whole() {
    let folder = empty_folder("undelete");
    create_account(&folder, "ada");
    let process = Process::start(&folder);
    let browser = Browser::new(&process, "ada");
    let mut laptop = Laptop::new(&process, "ada");
    laptop.put(b"bytes");
    laptop.put(b"new");
    laptop.change(&vec![
        new_folder(1, 0, "Uni"),
        new_folder(2, 1, "Studium"),
        new_folder(3, 2, "empty"),
        file(4, 2, "a", b"bytes"),
        new_folder(5, 2, "deep"),
        file(6, 5, "a", b"bytes"),
        file(7, 2, "before", b"bytes"),
    ]);
    laptop.change(&vec![edit(4, b"new")]);
    let alone = delete(&browser, 7);
    let before = paths(&laptop.tree());
    let seen = browser.seen();
    let deletion = delete(&browser, 2);
    // The answer was lost.
    let (status, again) = browser.ask("delete", &after(&seen, 2));
    assert_eq!((status, &again["deletion"]), (200, &deletion));
    assert_ne!(alone, deletion);

    let whole = json!(["Uni/Studium", 2, 8, BROWSER]);
    assert_eq!(deleted_folders(&browser), [whole]);
    let deleted = browser.json("deleted");
    assert_eq!(deleted["folders"][0]["deletion"], deletion);
    let files = deleted["files"].as_array().unwrap().iter();
    let files: BTreeMap<_, _> = files
        .map(|it| (it["path"].as_str().unwrap(), it.get("folder")))
        .collect();
    let first = json!(0);
    let expected = [
        ("Uni/Studium/a", Some(&first)),
        ("Uni/Studium/before", None),
        ("Uni/Studium/deep/a", Some(&first)),
    ];
    assert_eq!(files, BTreeMap::from(expected));

    let undelete = json!({ "deletion": deletion });
    let (status, back) = browser.ask("undelete", &undelete);
    assert_eq!(status, 200, "{back}");
    let id = u128::from_str_radix(back["id"].as_str().unwrap(), 16).unwrap();
    let expected = json!({
        "id": back["id"], "parent": format!("{:032x}", 1), "name": "Studium", "path": "Uni/Studium",
        "files": 2, "made": 0,
    });
    assert_eq!(back, expected);
    let tree = laptop.tree();
    assert_eq!(paths(&tree), before);
    assert_ne!(id, 2, "a device could not tell that it was deleted");
    // Its files have their versions.
    let file = tree.at(FileId(id), "a").unwrap();
    let versions = browser.json(&format!("versions/{:032x}", file.0));
    let versions = versions["versions"].as_array().unwrap().len();
    assert_eq!(versions, 2);
    assert_eq!(browser.bytes(&format!("file/{:032x}", file.0)), b"new");

    // A second time does nothing, wherever it is by now.
    laptop.change(&vec![place_op(id, 0, "moved")]);
    let len = laptop.journal().len();
    for ask in [
        undelete.clone(),
        json!({ "deletion": deletion, "name": "other" }),
    ] {
        let (status, again) = browser.ask("undelete", &ask);
        assert_eq!((status, &again["id"]), (200, &back["id"]));
        assert_eq!(
            (&again["path"], &again["files"]),
            (&json!("moved"), &json!(2))
        );
    }
    assert_eq!(laptop.journal().len(), len);
    // It is not missing any more, also not at the old place.
    let deleted = browser.json("deleted");
    assert_eq!(deleted["folders"], json!([]));
    assert_eq!(deleted["files"].as_array().unwrap().len(), 1);

    let last = delete(&browser, id);
    assert_eq!(browser.post("undelete", &undelete), refused(404, ""));
    assert_eq!(
        browser.post("undelete", &json!({ "deletion": last })),
        done()
    );
    // One file, into its folder, which came back twice since and has another name.
    let (status, back) = browser.ask("undelete", &json!({ "deletion": alone }));
    assert_eq!(
        (status, &back["path"], &back["made"]),
        (200, &json!("moved/before"), &json!(0))
    );
    laptop.tree();
}

/// Each file in the list has a deletion of its own, also one that went with its folder.
#[test]
fn a_deleted_file_comes_back_alone() {
    let folder = empty_folder("undelete-file");
    create_account(&folder, "ada");
    let process = Process::start(&folder);
    let browser = Browser::new(&process, "ada");
    let mut laptop = Laptop::new(&process, "ada");
    laptop.put(b"bytes");
    laptop.put(b"new");
    laptop.change(&vec![
        new_folder(1, 0, "trip"),
        new_folder(2, 1, "deep"),
        file(3, 1, "a", b"bytes"),
        file(4, 1, "b", b"bytes"),
        file(5, 2, "c", b"bytes"),
        file(6, 2, "d", b"bytes"),
    ]);
    let gone = || -> BTreeMap<String, Value> {
        let deleted = browser.json("deleted");
        let files = deleted["files"].as_array().unwrap().iter();
        files
            .map(|it| {
                let undelete = json!({ "deletion": it["deletion"] });
                (it["path"].as_str().unwrap().into(), undelete)
            })
            .collect()
    };
    // Where it is and in which folder, and how many were made for it.
    let come_back = |undelete: &Value| {
        let (status, back) = browser.ask("undelete", undelete);
        assert_eq!((status, &back["files"]), (200, &json!(1)), "{back}");
        let [path, parent] = ["path", "parent"].map(|it| back[it].as_str().unwrap().to_owned());
        (path, parent, back["made"].as_u64().unwrap())
    };

    // Its folder has another name and another place.
    let trip = format!("{:032x}", 1);
    delete(&browser, 3);
    laptop.change(&vec![new_folder(7, 0, "2026"), place_op(1, 7, "journey")]);
    let a = gone()["trip/a"].clone();
    assert_eq!(come_back(&a), ("2026/journey/a".into(), trip.clone(), 0));
    assert!(gone().is_empty());
    // What has its name now stays.
    delete(&browser, 4);
    laptop.change(&vec![file(8, 1, "b", b"new")]);
    let taken = json!({ "error": "taken", "path": "2026/journey/b" });
    let named = |undelete: &Value, name: &str| {
        let mut undelete = undelete.clone();
        undelete["name"] = name.into();
        undelete
    };
    let deletion = json!({ "deletion": delete(&browser, 8) });
    laptop.change(&vec![file(9, 1, "b", b"bytes")]);
    assert_eq!(browser.ask("undelete", &deletion), (409, taken));
    assert_eq!(browser.bytes(&format!("file/{:032x}", 9)), b"bytes");
    let (path, ..) = come_back(&named(&deletion, "b (2)"));
    assert_eq!(path, "2026/journey/b (2)");

    // Its folder is gone. What came back first makes it anew, and the others find it, whatever it is
    // called by then.
    delete(&browser, 1);
    let files = gone();
    let names = ["a", "b", "b (2)", "deep/c", "deep/d"].map(|name| format!("2026/journey/{name}"));
    assert!(files.keys().eq(&names), "{files:?}");
    let (path, made, count) = come_back(&files[&names[0]]);
    assert_eq!((&*path, count), ("2026/journey/a", 1));
    let id = u128::from_str_radix(&made, 16).unwrap();
    laptop.change(&vec![place_op(id, 0, "back")]);
    let b = ("back/b".into(), made.clone(), 0);
    assert_eq!(come_back(&files[&names[1]]), b);
    let (path, deep, count) = come_back(&files[&names[3]]);
    assert_eq!((&*path, count), ("back/deep/c", 1));
    let id = u128::from_str_radix(&deep, 16).unwrap();
    laptop.change(&vec![place_op(id, 0, "deeper")]);
    let d = ("deeper/d".into(), deep, 0);
    assert_eq!(come_back(&files[&names[4]]), d);
    // Twice is once.
    let len = laptop.journal().len();
    assert_eq!(come_back(&files[&names[1]]), b);
    assert_eq!(laptop.journal().len(), len);
    // The `b` before the one that came back is still gone, and nothing has its place any more.
    assert!(gone().keys().eq([&names[1], &names[2]]));

    // Nothing of the folder is missing after it came back whole, also not what had come back alone.
    let whole = json!({ "deletion": browser.json("deleted")["folders"][0]["deletion"] });
    let (status, back) = browser.ask("undelete", &whole);
    assert_eq!(status, 200, "{back}");
    assert!(gone().is_empty());
}

/// All that can come back is in the list, also two files of the same path. But if a program saves by putting
/// a new file in the place of the old one, that is no deletion for its user.
#[test]
fn an_older_deleted_file_is_still_in_the_list() {
    let folder = empty_folder("undelete-older");
    create_account(&folder, "ada");
    let process = Process::start(&folder);
    let browser = Browser::new(&process, "ada");
    let mut laptop = Laptop::new(&process, "ada");
    for bytes in [&b"older"[..], b"newer", b"saved"] {
        laptop.put(bytes);
    }
    laptop.change(&vec![file(1, 0, "note", b"older")]);
    let older = delete(&browser, 1);
    laptop.change(&vec![file(2, 0, "note", b"saved")]);
    let gone_too = (Op::Delete { id: FileId(2) }, Vec::new());
    laptop.change(&vec![gone_too, file(3, 0, "note", b"newer")]);
    let newer = delete(&browser, 3);
    let gone = || {
        let deleted = browser.json("deleted");
        let files = deleted["files"].as_array().unwrap().iter();
        files.map(|it| it["deletion"].clone()).collect::<Vec<_>>()
    };
    assert_eq!(gone(), [newer.clone(), older.clone()]);

    let come_back = |deletion: &Value| {
        let (status, back) = browser.ask("undelete", &json!({ "deletion": deletion }));
        assert_eq!((status, &back["path"]), (200, &json!("note")), "{back}");
        u128::from_str_radix(back["id"].as_str().unwrap(), 16).unwrap()
    };
    let id = come_back(&newer);
    // What a program replaced is only among the versions.
    assert_eq!(gone(), std::slice::from_ref(&older));
    let versions = browser.json(&format!("versions/{id:032x}"));
    assert_eq!(versions["versions"].as_array().unwrap().len(), 3);

    laptop.change(&vec![place_op(id, 0, "other")]);
    let left = gone();
    let [saved, last] = &left[..] else {
        panic!("{left:?}");
    };
    assert_eq!(last, &older);
    // A folder has no versions of it.
    assert_eq!(browser.post("create", &at(4, 0, "note")), done());
    assert_eq!(gone(), left);
    laptop.change(&vec![place_op(4, 0, "folder")]);
    for (deletion, bytes) in [(saved, b"saved"), (last, b"older")] {
        let id = come_back(deletion);
        assert_eq!(browser.bytes(&format!("file/{id:032x}")), bytes);
        laptop.change(&vec![place_op(id, 4, str::from_utf8(bytes).unwrap())]);
    }
    assert!(gone().is_empty());

    // The same twice is once.
    for id in [5, 6] {
        laptop.change(&vec![file(id, 0, "again", b"newer")]);
        delete(&browser, id);
    }
    assert_eq!(gone().len(), 1);
}

/// Without what is another one afterwards.
fn without_ids(mut value: Value) -> Value {
    match &mut value {
        Value::Array(values) => values
            .iter_mut()
            .for_each(|it| *it = without_ids(it.take())),
        Value::Object(values) => {
            values.retain(|name, _| !["id", "parent", "seen", "version"].contains(&&**name));
            values
                .values_mut()
                .for_each(|it| *it = without_ids(it.take()));
        }
        _ => {}
    }
    value
}

/// For users it is as if it had never happened: the same dates, devices and versions, and nothing of it is
/// among the last changes.
#[test]
fn a_deletion_that_was_undone_leaves_no_trace() {
    let folder = empty_folder("undelete-dates");
    create_account(&folder, "ada");
    let process = Process::start(&folder);
    let mut laptop = Laptop::new(&process, "ada");
    laptop.put(b"bytes");
    laptop.put(b"new");
    laptop.change(&vec![
        new_folder(1, 0, "folder"),
        file(2, 0, "older", b"bytes"),
        file(3, 1, "a", b"bytes"),
        new_folder(4, 1, "deep"),
        file(5, 4, "b", b"bytes"),
        file(6, 0, "newer", b"bytes"),
    ]);
    laptop.change(&vec![edit(3, b"new"), place_op(4, 1, "deeper")]);
    drop(process);
    let database = account(&folder).join("journal.sqlite");
    let database = rusqlite::Connection::open(database).unwrap();
    let dated = "UPDATE journal SET time = 1000000 + 1000 * entry";
    database.execute(dated, ()).unwrap();
    drop(database);

    let process = Process::start(&folder);
    let browser = Browser::new(&process, "ada");
    laptop.remote = Remote::new(&process.url(), &laptop.token);
    // The id of what is at this path.
    let id = |path: &str| {
        path.split('/').fold(format!("{:032x}", 0), |parent, name| {
            let folder = browser.json(&format!("folder/{parent}"));
            let mut entries = folder["entries"].as_array().unwrap().iter();
            let entry = entries.find(|it| it["name"] == name);
            entry.unwrap()["id"].as_str().unwrap().into()
        })
    };
    let number = |path: &str| u128::from_str_radix(&id(path), 16).unwrap();
    let everything = |top: &str| {
        let folders = [top.into(), format!("{top}/deeper")];
        let files = [format!("{top}/a"), format!("{top}/deeper/b")];
        let folders = folders.map(|path| format!("folder/{}", id(&path)));
        let files = files.map(|path| format!("versions/{}", id(&path)));
        let lists = [format!("folder/{ROOT}"), "recent".into()];
        let all = lists.into_iter().chain(folders).chain(files);
        all.map(|what| without_ids(browser.json(&what)))
            .collect::<Vec<_>>()
    };
    let before = everything("folder");
    let versions = before[4]["versions"].as_array().unwrap();
    assert_eq!(versions.len(), 2);
    assert_eq!(versions[0]["device"], "laptop");
    assert_eq!(versions[0]["changed"], 1_007_000);

    // Whole, also a second time, and a single file, whose folder is made anew.
    for _ in 0..2 {
        let undelete = json!({ "deletion": delete(&browser, number("folder")) });
        assert_eq!(browser.post("undelete", &undelete), done());
        assert_eq!(everything("folder"), before);
    }
    delete(&browser, number("folder"));
    let deleted = browser.json("deleted");
    let files = deleted["files"].as_array().unwrap();
    for name in ["folder/deeper/b", "folder/a"] {
        let file = files.iter().find(|it| it["path"] == name).unwrap();
        let undelete = json!({ "deletion": file["deletion"] });
        assert_eq!(browser.post("undelete", &undelete), done());
    }
    assert_eq!(everything("folder"), before);

    // The versions stay with a file whose folder got another name meanwhile, and can come back.
    let deletion = delete(&browser, number("folder/a"));
    laptop.change(&vec![place_op(number("folder"), 0, "other")]);
    let undelete = json!({ "deletion": deletion });
    assert_eq!(browser.post("undelete", &undelete), done());
    let a = format!("versions/{}", id("other/a"));
    let versions = browser.json(&a);
    let mut expected = before[4].clone();
    expected["path"] = "other/a".into();
    assert_eq!(without_ids(versions.clone()), expected);
    let old = &versions["versions"][1]["version"];
    let restore = json!({ "path": "other/a", "version": old, "seen": versions["seen"] });
    assert_eq!(browser.post("restore", &restore), done());
    assert_eq!(browser.bytes(&format!("file/{}", id("other/a"))), b"bytes");

    // A change after that is one. An old version that came back has no device.
    let versions = browser.json(&a);
    let versions = versions["versions"].as_array().unwrap();
    assert_eq!(versions.len(), 3);
    assert_eq!(
        (&versions[0]["device"], &versions[0]["current"]),
        (&Value::Null, &json!(true))
    );
    assert_eq!(browser.json("recent")["files"][0]["path"], "other/a");
}

/// Nothing is replaced, and nothing comes back without its place.
#[test]
fn a_deletion_says_what_is_in_its_way() {
    let folder = empty_folder("undelete-way");
    create_account(&folder, "ada");
    create_account(&folder, "bob");
    let process = Process::start(&folder);
    let browser = Browser::new(&process, "ada");
    let mut laptop = Laptop::new(&process, "ada");
    laptop.put(b"bytes");
    laptop.change(&vec![
        new_folder(1, 0, "a"),
        new_folder(2, 1, "b"),
        file(3, 2, "file", b"bytes"),
    ]);
    let inner = delete(&browser, 2);
    let undelete = |deletion: &Value| browser.ask("undelete", &json!({ "deletion": deletion }));

    laptop.change(&vec![new_folder(4, 1, "b")]);
    let len = laptop.journal().len();
    let taken = |path: &str| (409, json!({ "error": "taken", "path": path }));
    assert_eq!(undelete(&inner), taken("a/b"));
    let other = |name: &str| json!({ "deletion": inner, "name": name });
    assert_eq!(browser.ask("undelete", &other("b")), taken("a/b"));
    let too_long = "x".repeat(256);
    for name in ["", "..", "x/y", ".git", &*too_long] {
        assert_eq!(browser.post("undelete", &other(name)), refused(400, "name"));
    }
    let into = |parent: u128| json!({ "deletion": inner, "parent": format!("{parent:032x}") });
    for parent in [3, 9] {
        assert_eq!(browser.post("undelete", &into(parent)), refused(404, ""));
    }
    assert_eq!(laptop.journal().len(), len);
    let (status, back) = browser.ask("undelete", &other("b (2)"));
    assert_eq!((status, &back["path"]), (200, &json!("a/b (2)")));
    let id = u128::from_str_radix(back["id"].as_str().unwrap(), 16).unwrap();

    // One after the other, like the notices that offer it. The folder that came back is another one.
    let inner = delete(&browser, id);
    let outer = delete(&browser, 1);
    assert_eq!(undelete(&outer).0, 200);
    let (_, back) = undelete(&inner);
    assert_eq!(
        (&back["path"], &back["made"]),
        (&json!("a/b (2)"), &json!(0))
    );
    let tree = laptop.tree();
    let expected = ["a", "a/b", "a/b (2)", "a/b (2)/file"];
    assert!(paths(&tree).into_keys().eq(expected));

    // Without the folder above, and with something else there.
    let a = tree.at(FileId::ROOT, "a").unwrap();
    let id = tree.at(a, "b (2)").unwrap();
    let inner = delete(&browser, id.0);
    delete(&browser, a.0);
    laptop.change(&vec![file(5, 0, "a", b"bytes")]);
    assert_eq!(undelete(&inner), taken("a"));
    laptop.change(&vec![place_op(5, 0, "another")]);
    let (_, back) = undelete(&inner);
    assert_eq!(
        (&back["path"], &back["made"]),
        (&json!("a/b (2)"), &json!(1))
    );

    // The answer to something that is no deletion, or not one of this account.
    let len = laptop.journal().len();
    let (seen, bob) = (browser.seen(), Browser::new(&process, "bob"));
    assert_eq!(undelete(&seen).0, 404);
    let foreign = json!({ "deletion": inner });
    assert_eq!(bob.post("undelete", &foreign), refused(409, "changed"));
    for made_up in ["", "1", &format!("1-{}", "0".repeat(64)), "99999-ab"] {
        assert_eq!(undelete(&json!(made_up)).0, 409, "{made_up}");
    }
    assert_eq!(laptop.journal().len(), len);
}

/// It sends one request for each file, and meanwhile others do something too.
#[test]
fn what_a_computer_deleted_is_one_folder() {
    let folder = empty_folder("undelete-device");
    create_account(&folder, "ada");
    let process = Process::start(&folder);
    let browser = Browser::new(&process, "ada");
    let mut laptop = Laptop::new(&process, "ada");
    laptop.put(b"bytes");
    laptop.change(&vec![
        new_folder(1, 0, "folder"),
        new_folder(2, 1, "inside"),
        file(3, 2, "a", b"bytes"),
        file(4, 1, "b", b"bytes"),
        file(5, 0, "other", b"bytes"),
    ]);
    let before = paths(&laptop.tree());
    let gone = |id| vec![(Op::Delete { id: FileId(id) }, Vec::new())];
    // A program that saved by replacing it.
    laptop.change(&gone(4));
    laptop.change(&vec![file(6, 1, "b", b"bytes")]);
    for id in [5, 3, 2] {
        laptop.change(&gone(id));
    }
    assert_eq!(browser.post("create", &at(7, 0, "new")), done());
    laptop.change(&gone(6));
    laptop.change(&gone(1));

    let whole = json!(["folder", 2, 10, "laptop"]);
    assert_eq!(deleted_folders(&browser), [whole]);
    let deleted = browser.json("deleted");
    assert_eq!(deleted["files"].as_array().unwrap().len(), 3);
    let undelete = json!({ "deletion": deleted["folders"][0]["deletion"] });
    assert_eq!(browser.post("undelete", &undelete), done());
    let mut now = paths(&laptop.tree());
    assert_eq!(now.remove("new"), Some(Kind::Folder));
    now.extend(
        before
            .get_key_value("other")
            .map(|(path, kind)| (path.clone(), *kind)),
    );
    assert_eq!(now, before);

    // Two that are the same twice are one, and an empty one is there too.
    for id in [10, 11] {
        assert_eq!(browser.post("create", &at(id, 0, "empty")), done());
        delete(&browser, id);
    }
    assert_eq!(deleted_folders(&browser), [json!(["empty", 0, 0, BROWSER])]);
    assert_eq!(browser.post("create", &at(12, 0, "empty")), done());
    assert_eq!(deleted_folders(&browser), [] as [Value; 0]);
}

/// One that was there and one that was away all the time.
#[test]
fn computers_get_what_came_back() {
    let folder = empty_folder("undelete-devices");
    create_account(&folder, "ada");
    let process = Process::start(&folder);
    let browser = Browser::new(&process, "ada");
    let mut computers = ["first", "second"].map(|name| {
        let (number, token) = client::login(&process.url(), "ada", PASSWORD, name).unwrap();
        let [state, synced] = ["state", "synced"].map(|part| folder.join(name).join(part));
        fs::create_dir_all(&synced).unwrap();
        let remote = Remote::new(&process.url(), &token);
        let device = client::Device::open(&state, &synced, remote, number).unwrap();
        (synced, device)
    });
    let [(first, _), (second, _)] = &computers;
    let (first, second) = (first.clone(), second.clone());
    fs::create_dir_all(first.join("folder/inside/empty")).unwrap();
    for (path, bytes) in [("folder/a", "one"), ("folder/inside/b", "two")] {
        fs::write(first.join(path), bytes).unwrap();
    }
    for (_, device) in &mut computers {
        device.sync().unwrap();
    }
    assert!(second.join("folder/inside/empty").is_dir());

    let root = browser.folder(0);
    let id = root["entries"][0]["id"].as_str().unwrap();
    let deletion = delete(&browser, u128::from_str_radix(id, 16).unwrap());
    computers[0].1.sync().unwrap();
    assert!(!first.join("folder").exists());
    assert_eq!(
        browser.post("undelete", &json!({ "deletion": deletion })),
        done()
    );
    for _ in 0..2 {
        for (_, device) in &mut computers {
            device.sync().unwrap();
        }
    }
    for synced in [&first, &second] {
        assert_eq!(fs::read(synced.join("folder/a")).unwrap(), b"one");
        assert_eq!(fs::read(synced.join("folder/inside/b")).unwrap(), b"two");
        assert!(synced.join("folder/inside/empty").is_dir());
        // No copy because of a conflict.
        assert_eq!(fs::read_dir(synced.join("folder")).unwrap().count(), 2);
    }
    assert_eq!(deleted_folders(&browser), [] as [Value; 0]);
}

/// Nobody waits for the undo of a mistake, and it does not read the files.
#[test]
fn thousands_of_files_come_back_at_once() {
    const FILES: u128 = 2_000;
    let folder = empty_folder("undelete-many");
    create_account(&folder, "ada");
    let process = Process::start(&folder);
    let browser = Browser::new(&process, "ada");
    let mut laptop = Laptop::new(&process, "ada");
    let contents: Vec<_> = (0..20).map(|number| some_bytes(number, 1000)).collect();
    for bytes in &contents {
        laptop.put(bytes);
    }
    let mut batch = vec![new_folder(1, 0, "folder")];
    batch.extend((0..20).map(|number| new_folder(2 + number, 1, &format!("folder {number}"))));
    let files = iter::zip(0..FILES, contents.iter().cycle());
    batch.extend(files.map(|(number, bytes)| {
        file(
            100 + number,
            2 + number % 20,
            &format!("file {number}"),
            bytes,
        )
    }));
    laptop.change(&batch);
    let before = paths(&laptop.tree());
    // Whoever reads them would notice, and with real files that takes minutes.
    for bytes in &contents {
        damage(&folder, &blake3::hash(bytes));
    }

    let deletion = delete(&browser, 1);
    assert_eq!(laptop.tree(), Tree::default());
    let start = Instant::now();
    let (status, back) = browser.ask("undelete", &json!({ "deletion": deletion }));
    let took = start.elapsed();
    // Not with `println`, which is only shown if the test fails.
    writeln!(io::stdout(), "{FILES} files came back in {took:?}").unwrap();
    assert_eq!((status, &back["files"]), (200, &json!(FILES)));
    assert!(took < Duration::from_secs(2), "{took:?}");
    assert_eq!(paths(&laptop.tree()), before);
}

fn ask_text(process: &Process, what: &str, headers: &[(&str, &str)], body: &str) -> Value {
    let answer = ask(process, what, headers, body.as_bytes());
    assert_eq!(answer.status, 200);
    serde_json::from_slice(&answer.body.unwrap()).unwrap()
}

fn now() -> i64 {
    let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH);
    now.unwrap().as_secs().cast_signed()
}

/// All of these ids, paths and versions are there, but in the account of somebody else.
#[test]
fn nobody_reaches_the_files_of_others() {
    let folder = empty_folder("others");
    create_account(&folder, "ada");
    create_account(&folder, "bob");
    let process = Process::start(&folder);
    let ada = Browser::new(&process, "ada");
    let bob = Browser::new(&process, "bob");
    assert_eq!(ada.post("create", &at(1, 0, "folder")), done());
    assert_eq!(ada.upload(&at(2, 1, "file"), b"secret"), done());
    let mut laptop = Laptop::new(&process, "ada");
    let journal = laptop.journal().to_vec();

    let seen = &bob.seen();
    for path in ["folder", "file", "versions"] {
        for id in [1, 2] {
            assert_eq!(bob.get(&format!("{path}/{id:032x}")).status, 404);
        }
    }
    assert_eq!(bob.get(&format!("file/{:032x}?version=2", 2)).status, 404);
    assert_eq!(bob.json("deleted")["files"], json!([]));
    // Also with what Ada has seen.
    for seen in [seen, &ada.seen()] {
        assert_eq!(bob.post("delete", &after(seen, 1)).0, 404);
        assert_eq!(bob.post("move", &move_to(seen, 2, 0, "mine")).0, 404);
        assert_eq!(bob.upload(&after(seen, 2), b"other").0, 404);
    }
    assert_eq!(bob.post("create", &at(3, 1, "in there")).0, 404);
    assert_eq!(bob.upload(&at(3, 1, "in there"), b"bytes").0, 404);
    let restore = json!({ "path": "folder/file", "version": 2, "seen": seen });
    assert_eq!(bob.post("restore", &restore).0, 404);
    // Nothing happens to a browser of Ada either.
    let browsers = &ada.json("browsers")["browsers"];
    assert_eq!(browsers.as_array().unwrap().len(), 1);
    let sign_out = json!({ "password": PASSWORD, "id": browsers[0]["id"] });
    assert_eq!(bob.post("browsers/out", &sign_out), done());
    let device = &ada.json("devices")["devices"][0]["id"];
    let sign_out = json!({ "password": PASSWORD, "id": device });
    assert_eq!(bob.post("devices/out", &sign_out), done());
    assert_ne!(bob.json("browsers")["browsers"][0], browsers[0]);
    assert_eq!(bob.json("folders"), json!({ "folders": [], "cut": false }));
    assert_eq!(ada.json("folders")["folders"][0]["name"], "folder");
    assert_eq!(laptop.journal(), journal);
    assert_eq!(Laptop::new(&process, "bob").journal(), []);

    // Whoever has no session at all gets nothing, and neither does one that has ended.
    let logout = [APP, ("cookie", &*ada.cookie), ADA];
    assert_eq!(ask(&process, "POST /web/logout", &logout, b"").status, 200);
    let nobody = Browser {
        process: &process,
        cookie: "a=b".into(),
        account: "ada".into(),
    };
    for stranger in [&ada, &nobody] {
        let lists = [
            "deleted",
            "recent",
            "search?q=e",
            "devices",
            "folders",
            "browsers",
        ]
        .map(String::from);
        let gets = lists
            .into_iter()
            .chain(["folder", "file", "versions"].map(|path| format!("{path}/{:032x}", 2)));
        for path in gets {
            assert_eq!(stranger.get(&path).status, 401, "{path}");
        }
        let seen = &json!("0-");
        let others = json!({ "password": PASSWORD, "others": true });
        for (path, body) in [
            ("create", at(5, 0, "new")),
            ("move", move_to(seen, 2, 0, "new")),
            ("delete", after(seen, 2)),
            ("restore", restore.clone()),
            ("part/end", json!({ "upload": "1" })),
            ("browsers/out", others.clone()),
            ("devices/out", others),
            (
                "password",
                json!({ "old": PASSWORD, "new": "a new password" }),
            ),
        ] {
            assert_eq!(stranger.post(path, &body).0, 401, "{path}");
        }
        assert_eq!(stranger.upload(&after(seen, 2), b"").0, 401);
        let parts = Parts {
            browser: stranger,
            upload: 1,
            place: at(5, 0, "new"),
            size: 5,
        };
        assert_eq!(parts.send(0, b"bytes").unwrap_err().0, 401);
    }
    assert_eq!(laptop.journal(), journal);
}

/// All windows of a browser have one cookie. After somebody else has signed in with one of them, the
/// others still show the files of the first.
#[test]
fn a_window_of_another_account_changes_nothing() {
    let folder = empty_folder("other-window");
    create_account(&folder, "ada");
    create_account(&folder, "bo ö%");
    let process = Process::start(&folder);
    let browser = Browser::new(&process, "bo ö%");
    for id in [1, 2, 3] {
        let place = at(id, 0, &format!("file {id}"));
        assert_eq!(browser.upload(&place, b"bytes"), done());
    }
    let first = browser.seen();
    assert_eq!(browser.post("delete", &after(&first, 3)), done());

    // All of this would work, as the end shows.
    let gone = &browser.json("deleted")["files"][0];
    let seen = &browser.seen();
    let restore = json!({ "path": gone["path"], "version": gone["version"], "seen": seen });
    let others = json!({ "password": PASSWORD, "others": true });
    let changes = [
        ("create", at(4, 0, "folder"), None),
        ("move", move_to(seen, 1, 0, "moved"), None),
        ("delete", after(seen, 2), None),
        ("restore", restore, None),
        // More than fits into the connection, and the browser still has to get the answer.
        ("upload", at(5, 0, "new"), Some(some_bytes(5, 20_000_000))),
        ("upload", after(seen, 1), Some(b"other bytes".to_vec())),
        ("part/end", json!({ "upload": "1" }), None),
        ("browsers/out", others.clone(), None),
        ("devices/out", others, None),
        (
            "password",
            json!({ "old": PASSWORD, "new": "a new password" }),
            None,
        ),
        ("logout", Value::Null, None),
    ];
    let change = |account: Option<&str>| {
        let one = |(path, body, bytes): &(&str, Value, Option<Vec<u8>>)| {
            let body = body.to_string();
            let mut headers = vec![
                APP,
                ("cookie", &*browser.cookie),
                ("content-type", "application/json"),
            ];
            // A header has only ASCII, and the password has more.
            headers.extend(bytes.as_ref().map(|_| ("lagune-file", &*body)));
            headers.extend(account.map(|account| ("lagune-account", account)));
            let bytes = bytes.as_deref().unwrap_or(body.as_bytes());
            outcome(ask(&process, &format!("POST /web/{path}"), &headers, bytes))
        };
        changes.iter().map(one).collect::<Vec<_>>()
    };
    let refused = (401, String::from("other_account"));
    let there = browser.folder(0);
    let chunks = count_all_chunks(&folder);
    for account in [None, Some("ada"), Some(""), Some("bo"), Some("Bo ö%25")] {
        // A header has only ASCII.
        let account = account.map(|name| name.replace('ö', "%C3%B6"));
        for said in change(account.as_deref()) {
            assert_eq!(said, refused, "{account:?}");
        }
    }
    assert_eq!(browser.folder(0), there);
    assert_eq!(count_all_chunks(&folder), chunks);

    // Nor does it show the files of the second as those of the first.
    let window = Browser {
        process: &process,
        cookie: browser.cookie.clone(),
        account: "ada".into(),
    };
    let lists = [
        "deleted",
        "recent",
        "search?q=e",
        "devices",
        "folders",
        "browsers",
    ]
    .map(String::from);
    let of_one = ["folder", "file", "versions"].map(|path| format!("{path}/{:032x}", 1));
    for path in lists.iter().chain(&of_one) {
        assert_eq!(outcome(window.get(path)), refused, "{path}");
    }
    // A link cannot say for whom it is.
    let headers = [APP, ("cookie", &*browser.cookie)];
    let what = format!("GET /web/{}", of_one[1]);
    assert_eq!(ask(&process, &what, &headers, b"").status, 200);

    assert_eq!(change(Some(&browser.account)), vec![done(); changes.len()]);
}

/// Of all accounts.
fn count_all_chunks(folder: &Path) -> usize {
    let entries = fs::read_dir(folder).unwrap();
    entries.map(|it| count_chunks(&it.unwrap().path())).sum()
}

/// A form can be sent by any page and without asking first, but it cannot say that it is JSON.
#[test]
fn a_form_changes_nothing() {
    let folder = empty_folder("form");
    create_account(&folder, "ada");
    let process = Process::start(&folder);
    let browser = Browser::new(&process, "ada");
    let body = at(1, 0, "folder").to_string();
    for kind in [
        "text/plain",
        "application/x-www-form-urlencoded",
        "multipart/form-data",
    ] {
        // Even if the browser were wrong about where it comes from.
        let headers = [
            APP,
            ("cookie", &*browser.cookie),
            ("content-type", kind),
            ADA,
        ];
        let answer = ask(&process, "POST /web/create", &headers, body.as_bytes());
        assert_eq!(answer.status, 415, "{kind}");
    }
    let headers = [APP, ("cookie", &*browser.cookie), ADA];
    let answer = ask(&process, "POST /web/upload", &headers, b"bytes");
    assert_eq!(answer.status, 400);
    assert_eq!(Laptop::new(&process, "ada").journal(), []);
}

/// The name of a page can lead to the computer of its visitor, and then the browser takes a server there
/// for the one of the page. Only the page itself gives it away.
#[test]
fn a_page_under_another_name_gets_nothing() {
    let folder = empty_folder("rebinding");
    create_account(&folder, "ada");
    let process = Process::start(&folder);
    let cookie = login(&process, "ada");
    let host = "evil.example:8000";
    let page = format!("http://{host}");
    // Without TLS, a browser does not send `Sec-Fetch-Site` to such a name.
    let headers = [("host", host), ("origin", &page), ("cookie", &cookie)];
    let body = login_body();
    for what in ["GET /web/deleted", "POST /web/login", "POST /web/create"] {
        assert_eq!(ask(&process, what, &headers, &body).status, 403, "{what}");
    }
    // What devices ask needs a password too, and nobody may guess it through the browsers of others.
    let login = protocol::encode(&("ada", PASSWORD, "laptop"));
    for what in ["/login", "/sync", "/devices", "/deleted"] {
        let answer = ask(&process, &format!("POST {what}"), &headers, &login);
        assert_eq!(answer.status, 403, "{what}");
        assert!(!answer.headers.contains_key("access-control-allow-origin"));
    }
    let answer = ask(&process, "POST /login", &[("host", host)], &login);
    assert_eq!(answer.status, 200);

    // No page can put ours into a frame, to make its visitor click on what they do not see.
    for (what, status) in [("/", 200), ("/app", 307), ("/web/deleted", 401)] {
        let answer = ask(&process, &format!("GET {what}"), &[APP], b"");
        assert_eq!(answer.status, status, "{what}");
        let policy = &answer.headers["content-security-policy"];
        assert!(policy.contains("frame-ancestors 'none'"), "{what}");
    }
}

fn login_body() -> Vec<u8> {
    let login = json!({ "name": "ada", "password": PASSWORD, "device": BROWSER });
    login.to_string().into()
}

/// Two browsers and a device change the same folder at the same moment. A folder may only be deleted with
/// what was seen in it.
#[test]
fn changes_at_the_same_moment_undo_nothing_unseen() {
    let folder = empty_folder("same-moment");
    create_account(&folder, "ada");
    let process = Process::start(&folder);
    let [first, second] = [(); 2].map(|()| Browser::new(&process, "ada"));
    let mut laptop = Laptop::new(&process, "ada");
    laptop.put(b"old");
    laptop.put(b"new");
    let (mut deleted, mut kept) = (0, 0);
    for round in 0..60 {
        let id = 10 * round + 10;
        laptop.change(&vec![
            new_folder(id, 0, &format!("folder {round}")),
            file(id + 1, id, "file", b"old"),
        ]);
        let seen = &first.seen();
        let start = &Barrier::new(3);
        let (delete, version, added) = thread::scope(|scope| {
            let delete = scope.spawn(|| {
                start.wait();
                first.post("delete", &after(seen, id))
            });
            let version = scope.spawn(|| {
                start.wait();
                second.upload(&after(seen, id + 1), b"from the browser")
            });
            let laptop = &mut laptop;
            let added = scope.spawn(move || {
                start.wait();
                // A device sends again after it has seen what the others did, unless that is impossible.
                loop {
                    let new = vec![file(id + 2, id, "added", b"new"), edit(id + 1, b"new")];
                    match laptop.sync(&new) {
                        Ok(true) => return true,
                        Ok(false) => {}
                        Err(_) => return false,
                    }
                }
            });
            (
                delete.join().unwrap(),
                version.join().unwrap(),
                added.join().unwrap(),
            )
        });
        let tree = laptop.tree();
        let is_there = |id| tree.get(FileId(id)).is_some();
        if delete == done() {
            deleted += 1;
            assert_eq!(version.0, 404, "round {round}: {version:?}");
            assert!(!added && !is_there(id) && !is_there(id + 1));
        } else {
            kept += 1;
            assert_eq!(delete, refused(409, "changed"));
            assert!(added && is_there(id) && is_there(id + 1) && is_there(id + 2));
            let versions = second.json(&format!("versions/{:032x}", id + 1));
            let sizes = versions["versions"].as_array().unwrap().iter();
            let sizes: Vec<_> = sizes.map(|it| it["size"].as_i64().unwrap()).collect();
            // The browser was first, or it has not changed anything.
            let expected = match version.0 {
                200 => vec![3, 16, 3],
                409 => vec![3, 3],
                _ => panic!("{version:?}"),
            };
            assert_eq!(sizes, expected, "round {round}");
        }
    }
    println!("{deleted} deleted, {kept} kept");
}

/// `kill -9` while a browser deletes a folder: all of it is gone or nothing.
#[test]
fn a_folder_is_never_deleted_by_half() {
    let folder = empty_folder("killed-deletion");
    create_account(&folder, "ada");
    let mut process = Process::start(&folder);
    let cookie = login(&process, "ada");
    let files = 3000;
    let mut outcomes = [0, 0];
    for round in 0..12_u32 {
        let first = u128::from(round) * 10_000 + 1;
        let mut batch = vec![new_folder(first, 0, &format!("folder {round}"))];
        batch.extend((1..=files).map(|number| {
            let (op, _) = file(first + number, first, &number.to_string(), b"");
            (op, Vec::new())
        }));
        Laptop::new(&process, "ada").change(&batch);
        let browser = Browser {
            process: &process,
            cookie: cookie.clone(),
            account: "ada".into(),
        };
        let body = after(&browser.seen(), first).to_string();
        let mut stream = TcpStream::connect(&process.address).unwrap();
        let request = format!(
            "POST /web/delete HTTP/1.1\r\nHost: cloud\r\nSec-Fetch-Site: same-origin\r\n\
             Cookie: {cookie}\r\nLagune-Account: ada\r\nContent-Type: application/json\r\nConnection: close\r\n\
             Content-Length: {}\r\n\r\n{body}",
            body.len()
        );
        stream.write_all(request.as_bytes()).unwrap();
        // Another moment in every round.
        thread::sleep(Duration::from_millis(4 * u64::from(round)));
        drop(process);
        let mut answer = Vec::new();
        let _ = stream.read_to_end(&mut answer);

        process = Process::start(&folder);
        let tree = Laptop::new(&process, "ada").tree();
        let left = tree.children(FileId(first)).count() as u128;
        let is_there = tree.get(FileId(first)).is_some();
        assert!(left == if is_there { files } else { 0 }, "{left} are left");
        assert!(!answer.starts_with(b"HTTP/1.1 200") || !is_there);
        outcomes[usize::from(is_there)] += 1;
    }
    println!("{outcomes:?} deleted and not deleted");
}

/// A folder can have 100,000 files. Whatever a browser asks about it, the devices go on.
#[test]
fn a_large_folder_holds_up_nobody() {
    let folder = empty_folder("large-folder");
    create_account(&folder, "ada");
    let process = Process::start(&folder);
    let mut laptop = Laptop::new(&process, "ada");
    let mut batch = vec![new_folder(1, 0, "folder")];
    batch.extend((0..100_000).map(|number| {
        let (op, _) = file(10 + number, 1, &format!("file {number}"), b"");
        (op, Vec::new())
    }));
    laptop.change(&batch);
    let browser = &Browser::new(&process, "ada");
    let seen = browser.seen();

    for what in [
        format!("folder/{:032x}", 1),
        format!("versions/{:032x}", 10),
        "deleted".into(),
    ] {
        let (took, slowest) = thread::scope(|scope| {
            let asked = scope.spawn(|| {
                let start = Instant::now();
                assert_eq!(browser.get(&what).status, 200);
                start.elapsed()
            });
            let mut slowest = Duration::ZERO;
            while !asked.is_finished() {
                let start = Instant::now();
                laptop.sync(&Batch::new()).unwrap();
                slowest = slowest.max(start.elapsed());
            }
            (asked.join().unwrap(), slowest)
        });
        println!("{what}: {took:?}, a device waited {slowest:?}");
        assert!(slowest < took / 2, "{what}: {took:?}, but {slowest:?}");
    }

    let start = Instant::now();
    assert_eq!(browser.post("delete", &after(&seen, 1)), done());
    println!("deleted in {:?}", start.elapsed());
    assert!(start.elapsed() < Duration::from_secs(20));
    assert_eq!(laptop.tree(), Tree::default());
}

/// Its user can do something about that, so it is not the same as any other error.
#[test]
fn a_full_disk_is_said_to_be_full() {
    let folder = empty_folder("full-disk");
    create_account(&folder, "ada");
    let mut strace = Command::new("strace");
    // With `-D` this process becomes the server, so it can be killed as always.
    strace.args(["-D", "-f", "-qq", "-o", "/dev/null"]);
    strace.args(["-e", "trace=?rename,?renameat,?renameat2"]);
    strace.args(["-e", "inject=?rename,?renameat,?renameat2:error=ENOSPC"]);
    let process = Process::start_with(strace, &folder, "127.0.0.1:0", &[]);
    let browser = Browser::new(&process, "ada");
    assert_eq!(
        browser.upload(&at(1, 0, "file"), b"bytes"),
        refused(507, "full")
    );
    assert_eq!(browser.folder(0)["entries"], json!([]));
}

/// What the page has with it if nobody is signed in.
const NOBODY: &str = r#"{"demo":false,"account":null,"root":null,"folders":null,"until":null}"#;

/// A file of ours as a browser gets it that is not signed in.
fn page(file: &str) -> Vec<u8> {
    let bytes = fs::read(Path::new(WEB).join(file)).unwrap();
    if !file.ends_with(".html") {
        return bytes;
    }
    let page = String::from_utf8(bytes).unwrap();
    let page = page.replace("{{name}}", "Lagune");
    page.replace("{{start}}", NOBODY).into()
}

/// A new file needs no change of the server, but it needs a type that it knows.
#[test]
fn every_file_of_the_app_and_the_website_is_there() {
    let app = Process::start(&empty_folder("pages"));
    let mut website = Command::new(env!("CARGO_BIN_EXE_lagune-server"));
    website
        .arg("site")
        .arg(empty_folder("pages-of-the-website"));
    website.arg("127.0.0.1:0");
    let website = Process::spawn(website);

    let mut files = vec![(&app, "style.css".to_string(), "/app/style.css".to_string())];
    for (process, folder, address) in [
        (&app, "dist", "/app"),
        (&app, "icons", "/app"),
        (&website, "dist", "/demo/app"),
        (&website, "site", "/site"),
    ] {
        let entries = fs::read_dir(Path::new(WEB).join(folder));
        for entry in entries.into_iter().flatten() {
            let name = entry.unwrap().file_name().into_string().unwrap();
            let address = match name.rsplit_once('.').unwrap() {
                // How the others are made, and where the pictures are from.
                (_, "md" | "txt" | "ts") | ("page", "html") => continue,
                ("index", "html") => "/".into(),
                (page, "html") => format!("/{page}"),
                // Where browsers and search engines look for them.
                (_, "ico" | "xml") => format!("/{name}"),
                _ => format!("{address}/{name}"),
            };
            files.push((process, format!("{folder}/{name}"), address));
        }
    }
    assert!(files.iter().any(|(.., address)| address == "/datenschutz"));
    for (process, file, address) in files {
        let answer = ask(process, &format!("GET {address}"), &[], b"");
        assert_eq!(answer.status, 200, "{address}");
        let kind = match file.rsplit('.').next().unwrap() {
            "html" => "text/html",
            "css" => "text/css",
            "js" => "text/javascript",
            "webp" => "image/webp",
            "jpg" | "jpeg" => "image/jpeg",
            "png" => "image/png",
            "svg" => "image/svg+xml",
            "ico" => "image/x-icon",
            "xml" => "application/xml",
            "webmanifest" => "application/manifest+json",
            other => panic!("what is {other}?"),
        };
        assert_eq!(answer.headers["content-type"], kind, "{file}");
        assert!(answer.body.unwrap() == page(&file), "{file}");

        // After an update it has another tag. A proxy that compresses it marks it as weak.
        let tag = &answer.headers["etag"];
        for (known, status) in [
            (&**tag, 304),
            (&format!("W/{tag}"), 304),
            ("\"other\"", 200),
        ] {
            let headers = [("if-none-match", known)];
            let answer = ask(process, &format!("GET {address}"), &headers, b"");
            assert_eq!(answer.status, status, "{address} {known}");
            assert_eq!(answer.headers["cache-control"], "private, no-cache");
        }
    }

    // The page has the files of somebody with it, so nobody may keep it.
    let answer = ask(&app, "GET /", &[], b"");
    assert_eq!(answer.headers["content-type"], "text/html");
    assert_eq!(answer.headers["cache-control"], "no-store");
    assert!(answer.body.unwrap() == page("index.html"));
    // Where the app was before.
    for old in ["GET /app", "GET /app/"] {
        let answer = ask(&app, old, &[], b"");
        assert_eq!((answer.status, &*answer.headers["location"]), (307, "/"));
    }
    // Whoever has a server of their own does not need the website.
    for what in ["/datenschutz", "/en", "/site/index.html", "/demo/"] {
        assert_eq!(ask(&app, &format!("GET {what}"), &[], b"").status, 404);
    }
}

/// What the page has with it, for whoever has this cookie.
fn start_of(process: &Process, headers: &[(&str, &str)]) -> (Value, String) {
    let answer = ask(process, "GET /", headers, b"");
    assert_eq!(answer.status, 200);
    let page = String::from_utf8(answer.body.unwrap()).unwrap();
    let (_, start) = page.split_once("id=\"start\">").unwrap();
    let (start, _) = start.split_once("</script>").unwrap();
    (serde_json::from_str(start).unwrap(), page)
}

/// So that the first thing that anybody sees are the files.
#[test]
fn the_page_has_the_first_folder_with_it() {
    let folder = empty_folder("start-data");
    create_account(&folder, "ada");
    let process = Process::start(&folder);
    let browser = Browser::new(&process, "ada");
    let attack = "<script>alert(1)<!--{{name}}";
    assert_eq!(browser.post("create", &at(1, 0, attack)), done());
    // A name cannot have a slash, but this has everything else that could end the element.
    assert_eq!(browser.post("create", &at(2, 1, "<\\u002fscript>")), done());

    let cookie = ("cookie", &*browser.cookie);
    let (start, page) = start_of(&process, &[cookie]);
    assert_eq!(start["demo"], false);
    assert_eq!(start["account"], "ada");
    assert_eq!(start["until"], Value::Null);
    assert_eq!(start["root"], browser.folder(0));
    assert_eq!(start["root"]["entries"][0]["name"], attack);
    assert_eq!(start["folders"], browser.json("folders"));
    let names = start["folders"]["folders"].as_array().unwrap().iter();
    let names: Vec<_> = names.map(|it| (&it["name"], &it["parent"])).collect();
    let [root, first] = [0, 1].map(|id| json!(format!("{id:032x}")));
    assert_eq!(
        names,
        [(&json!(attack), &root), (&json!("<\\u002fscript>"), &first)]
    );
    assert!(!page.contains("<script>alert"));

    let nobody: Value = serde_json::from_str(NOBODY).unwrap();
    assert_eq!(start_of(&process, &[]).0, nobody);
    assert_eq!(
        start_of(&process, &[("cookie", "__Host-token=7")]).0,
        nobody
    );
    assert_eq!(browser.post("logout", &Value::Null), done());
    assert_eq!(start_of(&process, &[cookie]).0, nobody);
}

#[test]
fn the_side_bar_gets_so_many_folders_and_no_more() {
    let folder = empty_folder("many-folders");
    create_account(&folder, "ada");
    let process = Process::start(&folder);
    let browser = Browser::new(&process, "ada");
    let mut laptop = Laptop::new(&process, "ada");
    laptop.put(b"bytes");
    let mut batch: Batch = (1..=999)
        .map(|id| new_folder(id, 0, &format!("folder {id}")))
        .collect();
    batch.push(new_folder(5000, 1, "inside"));
    batch.push(file(5001, 0, "file", b"bytes"));
    laptop.change(&batch);
    let folders = browser.json("folders");
    assert_eq!(folders["folders"].as_array().unwrap().len(), 1000);
    assert_eq!(folders["cut"], false);

    laptop.change(&vec![new_folder(5002, 0, "one more")]);
    let folders = browser.json("folders");
    let list = folders["folders"].as_array().unwrap();
    assert_eq!((list.len(), &folders["cut"]), (1000, &json!(true)));
    // What is the furthest away is not in it.
    assert!(list.iter().all(|it| it["name"] != "inside"));
}

/// Safari sends no cookie without TLS that wants it, and does not say where a request comes from. Firefox
/// is the same with the address in numbers.
#[test]
fn a_browser_on_this_computer_needs_no_tls() {
    let folder = empty_folder("localhost");
    create_account(&folder, "ada");
    let process = Process::start(&folder);
    let port = process.address.rsplit(':').next().unwrap();
    let json = ("content-type", "application/json");
    let sign_in = |headers: &[(&str, &str)]| {
        let headers = [headers, &[json]].concat();
        let mut answer = ask(&process, "POST /web/login", &headers, &login_body());
        (answer.status, answer.headers.remove("set-cookie"))
    };
    for name in ["localhost", "127.0.0.1", "[::1]"] {
        let host = format!("{name}:{port}");
        let host = ("host", &*host);
        let own = format!("http://{}", host.1);
        let own = ("origin", &*own);
        let (status, cookie) = sign_in(&[host, own]);
        assert_eq!(status, 200, "{name}");
        let cookie = cookie.unwrap();
        let (cookie, rules) = cookie.split_once("; ").unwrap();
        assert!(cookie.starts_with("lagune-token="), "{cookie}");
        assert_eq!(rules, "Path=/; HttpOnly; SameSite=Strict");

        let cookie = ("cookie", cookie);
        let status = |ask_for: &str, headers: &[(&str, &str)]| {
            let headers = [headers, &[cookie]].concat();
            ask(&process, ask_for, &headers, b"").status
        };
        let list = &format!("GET /web/folder/{ROOT}");
        let file = &format!("GET /web/file/{:032x}", 1);
        // What the app asks, and where a link to a file leads.
        assert_eq!(status(list, &[host, ADA]), 200);
        assert_eq!(status(file, &[host]), 404);
        // Everything that a page of somebody else could make its visitor send.
        let evil = ("origin", "http://evil.example");
        let other_port = ("origin", "http://localhost:1");
        for from in [evil, other_port, ("sec-fetch-site", "cross-site")] {
            assert_eq!(status(list, &[host, from]), 403, "{from:?}");
            assert_eq!(status(file, &[host, from]), 403, "{from:?}");
            assert_eq!(status("POST /web/logout", &[host, from]), 403);
            assert_eq!(sign_in(&[host, from]).0, 403, "{from:?}");
        }
        assert_eq!(status(list, &[host]), 403);
        assert_eq!(status("POST /web/logout", &[host]), 403);
        assert_eq!(sign_in(&[host]).0, 403);
        // Another name for this computer, for example of a page that wants to read what is here.
        let other = ("host", "evil.example");
        assert_eq!(status(list, &[other, ADA]), 403);
        assert_eq!(status(file, &[other]), 403);
        assert_eq!(status(list, &[other, ADA, APP]), 401, "a plain cookie");
        // It is the proxy that is on this computer, and the visitor is far away.
        for proxy in ["x-forwarded-for", "x-forwarded-proto", "forwarded", "via"] {
            assert_eq!(status(list, &[host, ADA, (proxy, "x")]), 403, "{proxy}");
            assert_eq!(status(list, &[host, ADA, APP, (proxy, "x")]), 401);
        }

        let logout = [host, own, ADA, cookie];
        let answer = ask(&process, "POST /web/logout", &logout, b"");
        assert_eq!(
            answer.headers["set-cookie"],
            "lagune-token=; Path=/; HttpOnly; SameSite=Strict; Max-Age=0"
        );
        assert_eq!(status(list, &[host, ADA]), 401);
    }

    // Everybody else keeps the strict one, also without TLS.
    let strict = "Path=/; Secure; HttpOnly; SameSite=Strict";
    let own = process.url();
    for headers in [
        [("host", "folder.example"), APP],
        [("x-forwarded-proto", "https"), APP],
        [("x-forwarded-for", "203.0.113.7"), APP],
    ] {
        let (status, cookie) = sign_in(&[&headers[..], &[("origin", &*own)]].concat());
        let cookie = cookie.unwrap();
        assert!(status == 200 && cookie.starts_with("__Host-token="));
        assert!(cookie.ends_with(strict), "{cookie}");
    }
}

/// The app on the home screen of a phone is closed all the time.
#[test]
fn a_browser_keeps_the_cookie_only_if_it_asks_for_that() {
    let folder = empty_folder("stays");
    create_account(&folder, "ada");
    let process = Process::start(&folder);
    let headers = [APP, ("content-type", "application/json")];
    for (stays, end) in [
        (false, "; SameSite=Strict"),
        (true, "; SameSite=Strict; Max-Age=15552000"),
    ] {
        let login =
            json!({ "name": "ada", "password": PASSWORD, "device": BROWSER, "stays": stays });
        let login = login.to_string();
        let answer = ask(&process, "POST /web/login", &headers, login.as_bytes());
        let cookie = &answer.headers["set-cookie"];
        assert!(cookie.ends_with(end), "{cookie}");
    }
}

/// From another browser, because somebody may have this one now.
#[test]
fn a_browser_that_is_signed_out_does_nothing_more() {
    let folder = empty_folder("signed-out");
    create_account(&folder, "ada");
    let process = Process::start(&folder);
    let mut laptop = Laptop::new(&process, "ada");
    // Much more than the system keeps for a connection.
    let chunk = vec![7; 4 * 1024 * 1024];
    laptop.put(&chunk);
    let (create, _) = file(20, 0, "large", &chunk.repeat(16));
    laptop.change(&vec![(create, vec![blake3::hash(&chunk); 16])]);
    let [stolen, own] = [(); 2].map(|()| Browser::new(&process, "ada"));

    let mut download = TcpStream::connect(&process.address).unwrap();
    let request = format!(
        "GET /web/file/{:032x} HTTP/1.1\r\nHost: cloud\r\nSec-Fetch-Site: same-origin\r\n\
         Cookie: {}\r\nLagune-Account: ada\r\nConnection: close\r\n\r\n",
        20, stolen.cookie
    );
    download.write_all(request.as_bytes()).unwrap();
    let mut start = [0; 1000];
    download.read_exact(&mut start).unwrap();
    assert!(start.starts_with(b"HTTP/1.1 200"));

    let account = account(&folder);
    let before = count_chunks(&account);
    let place = place(21, "endless");
    let upload = start_upload(&process.address, &stolen.cookie, &place, 1 << 40);
    let mut upload = upload.unwrap();
    upload.write_all(&some_bytes(1, 8_000_000)).unwrap();
    while count_chunks(&account) == before {
        thread::sleep(Duration::from_millis(1));
    }

    let list = own.json("browsers");
    let list = list["browsers"].as_array().unwrap();
    assert_eq!(list.len(), 2, "the laptop is no browser");
    for browser in list {
        assert_eq!(browser["name"], BROWSER);
        assert!((0..60).contains(&(now() - browser["seen"].as_i64().unwrap())));
    }
    assert_eq!([&list[0]["current"], &list[1]["current"]], [true, false]);
    let sign_out = |id: &Value| {
        let ask = json!({ "password": PASSWORD, "id": id });
        own.post("browsers/out", &ask)
    };
    // No browser, and then the device that syncs: neither is one of them.
    let device = laptop.remote.devices().unwrap();
    let device = device.iter().find(|(_, name)| name == "laptop").unwrap().0;
    for id in ["", "x", "7", &device.to_string()] {
        assert_eq!(sign_out(&json!(id)), done(), "{id}");
    }
    for (body, status) in [
        (json!({}), 422),
        (json!({ "others": true }), 422),
        (json!({ "password": PASSWORD, "id": 7 }), 422),
        (json!({ "password": PASSWORD, "others": "yes" }), 422),
        (json!({ "password": PASSWORD }), 400),
        (json!({ "password": PASSWORD, "others": false }), 400),
    ] {
        assert_eq!(own.post("browsers/out", &body).0, status, "{body}");
    }
    assert_eq!(
        own.json("browsers")["browsers"].as_array().unwrap().len(),
        2
    );
    laptop.sync(&Batch::new()).unwrap();

    assert_eq!(sign_out(&list[1]["id"]), done());
    assert_eq!(stolen.get("folders").status, 401);
    let mut rest = Vec::new();
    let _ = download.read_to_end(&mut rest);
    assert!(rest.len() < 16 * chunk.len(), "it got everything");
    assert!(!rest.ends_with(b"\r\n0\r\n\r\n"), "it looks whole");
    // Enough for another chunk, whatever had arrived. The server may hang up before it has all of it.
    let _ = upload.write_all(&some_bytes(2, 12_000_000));
    let patience = Some(Duration::from_secs(20));
    upload.set_read_timeout(patience).unwrap();
    let mut start = [0; 12];
    let answer = upload.read_exact(&mut start);
    answer.expect("the server waits for more");
    assert_eq!(&start, b"HTTP/1.1 401");

    let left = own.json("browsers");
    let left = left["browsers"].as_array().unwrap();
    assert_eq!((left.len(), &left[0]["id"]), (1, &list[0]["id"]));
    assert_eq!(laptop.journal().len(), 1);
}

#[test]
fn a_new_password_signs_out_all_other_browsers() {
    let folder = empty_folder("new-password");
    create_account(&folder, "ada");
    create_account(&folder, "bob");
    let process = Process::start(&folder);
    let [own, second, third] = [(); 3].map(|()| Browser::new(&process, "ada"));
    let bob = Browser::new(&process, "bob");
    let mut laptop = Laptop::new(&process, "ada");
    let change = |old: &str, new: &str| {
        let ask = json!({ "old": old, "new": new });
        own.post("password", &ask)
    };
    let is_in = |browser: &Browser| browser.get("folders").status == 200;
    let new = "zwölf Zeiche";

    // In characters, not in bytes.
    assert_eq!(change(PASSWORD, "elf Zeichen"), refused(400, "short"));
    assert_eq!(change(PASSWORD, "elf äöüßäöü"), refused(400, "short"));
    assert_eq!(change("wrong", new), refused(403, "password"));
    assert_eq!(change("wrong", "short"), refused(400, "short"));
    assert!(is_in(&own) && is_in(&second) && is_in(&third));

    let others = json!({ "password": PASSWORD, "others": true });
    assert_eq!(second.post("browsers/out", &others), done());
    assert!(!is_in(&own) && is_in(&second) && !is_in(&third));
    let own = Browser::new(&process, "ada");
    let change = |old: &str, new: &str| {
        let ask = json!({ "old": old, "new": new });
        own.post("password", &ask)
    };
    assert_eq!(change(PASSWORD, new), done());
    assert!(is_in(&own) && !is_in(&second) && is_in(&bob));
    laptop.sync(&Batch::new()).unwrap();
    let sign_in = |password| client::login(&process.url(), "ada", password, "test").is_ok();
    assert!(!sign_in(PASSWORD) && sign_in(new));
    assert_eq!(
        change(PASSWORD, "yet another one"),
        refused(403, "password")
    );

    // Whoever thinks that somebody knew the old one wants all computers out too.
    let ask = json!({ "old": new, "new": "yet another one", "devices": true });
    assert_eq!(own.post("password", &ask), done());
    assert!(is_denied(laptop.sync(&Batch::new())));
    assert!(is_in(&own) && is_in(&bob));
}

fn is_denied<T>(result: Result<T, client::Error>) -> bool {
    matches!(result, Err(client::Error::Refused(Refusal::Denied)))
}

/// Each token works only on the routes of its kind, and stays good there.
#[test]
fn a_browser_is_no_device_and_a_device_is_no_browser() {
    let folder = empty_folder("kinds");
    create_account(&folder, "ada");
    let process = Process::start(&folder);
    let browser = Browser::new(&process, "ada");
    let mut laptop = Laptop::new(&process, "ada");

    let (name, token) = browser.cookie.split_once('=').unwrap();
    let token = Hash::from_hex(token).unwrap();
    let as_device = Remote::new(&process.url(), token.as_bytes());
    assert!(is_denied(as_device.sync(1, Cursor::START, &Batch::new())));
    assert!(is_denied(as_device.put(b"bytes")));
    assert!(is_denied(as_device.signed_in()));
    assert!(is_denied(as_device.sign_out(PASSWORD, None)));

    let as_browser = Browser {
        process: &process,
        cookie: format!("{name}={}", Hash::from_bytes(laptop.token)),
        account: "ada".into(),
    };
    for path in ["folders", "devices", "browsers"] {
        assert_eq!(as_browser.get(path).status, 401, "{path}");
    }
    assert_eq!(as_browser.upload(&at(1, 0, "file"), b"bytes").0, 401);

    assert_eq!(laptop.journal(), []);
    assert_eq!(browser.get("folders").status, 200);
}

/// Somebody may have forgotten to sign out on the computer of somebody else. A computer that was off for
/// a year goes on.
#[test]
fn a_browser_ends_without_use_and_after_half_a_year() {
    let folder = empty_folder("expiry");
    create_account(&folder, "ada");
    let process = Process::start(&folder);
    let mut laptop = Laptop::new(&process, "ada");
    let database = rusqlite::Connection::open(folder.join("accounts.sqlite")).unwrap();
    // How many days ago all browsers signed in, and were used last.
    let backdate = |began: i64, heard: i64| {
        let [began, heard] = [began, heard].map(|days| now() - days * 86_400);
        let sql = "UPDATE devices SET began = ?1, heard = ?2 WHERE is_browser";
        database.execute(sql, (began, heard)).unwrap();
    };
    for (began, heard, status) in [
        (29, 29, 200),
        (179, 29, 200),
        (31, 31, 401),
        (179, 31, 401),
        (181, 0, 401),
    ] {
        let browser = Browser::new(&process, "ada");
        backdate(began, heard);
        assert_eq!(browser.get("folders").status, status, "{began} {heard}");
    }

    let late = Browser::new(&process, "ada");
    let place = place(20, "late");
    let mut upload = start_upload(&process.address, &late.cookie, &place, 5).unwrap();
    // Until the server has looked at the cookie.
    thread::sleep(Duration::from_secs(1));
    backdate(31, 31);
    upload.write_all(b"bytes").unwrap();
    let mut answer = String::new();
    upload.read_to_string(&mut answer).unwrap();
    assert!(answer.starts_with("HTTP/1.1 401"), "{answer}");

    let own = Browser::new(&process, "ada");
    let list = own.json("browsers");
    assert_eq!(list["browsers"].as_array().unwrap().len(), 1);
    let count = "SELECT count(*) FROM devices WHERE is_browser";
    let count: i64 = database.query_row(count, (), |row| row.get(0)).unwrap();
    assert_eq!(count, 1, "the others stay in the database");
    let sql = "UPDATE devices SET heard = ?1 WHERE NOT is_browser";
    database.execute(sql, [now() - 400 * 86_400]).unwrap();
    assert_eq!(laptop.journal(), []);
}

/// Their disk may hang, or a computer of theirs may send a lot.
#[test]
fn a_journal_that_is_in_use_holds_up_no_other_account() {
    let folder = empty_folder("journal-in-use");
    create_account(&folder, "bob");
    let of_bob = account(&folder).join("journal.sqlite");
    create_account(&folder, "ada");
    let process = Process::start(&folder);
    let _old = Browser::new(&process, "bob");
    let database = rusqlite::Connection::open(folder.join("accounts.sqlite")).unwrap();
    let sql = "UPDATE devices SET began = 0, heard = 0 WHERE is_browser";
    database.execute(sql, ()).unwrap();
    let [ada, bob] = ["ada", "bob"].map(|name| Browser::new(&process, name));
    assert_eq!(bob.get("folders").status, 200);

    let journal = rusqlite::Connection::open(of_bob).unwrap();
    journal.execute_batch("BEGIN IMMEDIATE").unwrap();
    for path in ["browsers", "devices"] {
        assert_eq!(ada.get(path).status, 200, "{path}");
    }
    let others = json!({ "password": PASSWORD, "others": true });
    thread::scope(|scope| {
        let signing_out = scope.spawn(|| bob.post("browsers/out", &others));
        // Until it is the turn of this password.
        thread::sleep(Duration::from_secs(1));
        login(&process, "ada");
        assert!(!signing_out.is_finished(), "ada had to wait for bob");
        journal.execute_batch("COMMIT").unwrap();
        assert_eq!(signing_out.join().unwrap(), done());
    });
}

/// Version 0.1.0 did not note when a browser has signed in, so its time begins with the first start.
#[test]
fn who_was_signed_in_before_there_was_an_end_stays() {
    let folder = empty_folder("before-expiry");
    create_account(&folder, "ada");
    let mut process = Process::start(&folder);
    let cookie = Browser::new(&process, "ada").cookie;
    let mut laptop = Laptop::new(&process, "ada");
    laptop.change(&vec![new_folder(1, 0, "folder")]);
    drop(process);
    let accounts = folder.join("accounts.sqlite");
    let change = |sql: &str| {
        let database = rusqlite::Connection::open(&accounts).unwrap();
        database.execute_batch(sql).unwrap();
    };
    change("ALTER TABLE devices DROP COLUMN began; UPDATE devices SET heard = 1;");

    process = Process::start(&folder);
    let status = |process: &Process| {
        let headers = [APP, ADA, ("cookie", &*cookie)];
        ask(process, "GET /web/folders", &headers, b"").status
    };
    assert_eq!(status(&process), 200);
    laptop.remote = Remote::new(&process.url(), &laptop.token);
    assert_eq!(laptop.journal().len(), 1);
    drop(process);

    // Only the first start, or it would never end.
    change("UPDATE devices SET began = began - 181 * 86400 WHERE is_browser;");
    process = Process::start(&folder);
    assert_eq!(status(&process), 401);
}

/// Whoever has only a token could lock out its owner otherwise.
#[test]
fn others_are_signed_out_only_with_the_password() {
    let folder = empty_folder("sign-out");
    create_account(&folder, "ada");
    let process = Process::start(&folder);
    let [own, other] = [(); 2].map(|()| Browser::new(&process, "ada"));
    let [mut laptop, mut phone, mut desktop] = [(); 3].map(|()| Laptop::new(&process, "ada"));
    let numbers = laptop.remote.signed_in().unwrap();
    assert_eq!(numbers.len(), 5);
    let list = own.json("devices");
    let ids = list["devices"].as_array().unwrap().iter();
    let ids: Vec<_> = ids.map(|it| it["id"].clone()).collect();
    assert_eq!(ids.len(), 3);

    for path in ["browsers/out", "devices/out"] {
        for mut body in [json!({ "others": true }), json!({ "id": ids[0] })] {
            body["password"] = "a guess".into();
            assert_eq!(own.post(path, &body), refused(403, "password"), "{path}");
        }
    }
    assert!(is_denied(laptop.remote.sign_out("a guess", None)));
    for it in &numbers {
        let device = Some(it.device);
        assert!(is_denied(laptop.remote.sign_out("a guess", device)));
    }
    assert_eq!(laptop.remote.signed_in().unwrap().len(), 5);

    let mut syncs =
        || [&mut laptop, &mut phone, &mut desktop].map(|it| !is_denied(it.sync(&Batch::new())));
    assert_eq!(syncs(), [true; 3]);
    let sign_out = json!({ "password": PASSWORD, "id": ids[0] });
    assert_eq!(own.post("devices/out", &sign_out), done());
    assert_eq!(syncs().iter().filter(|&&it| it).count(), 2);
    let sign_out = json!({ "password": PASSWORD, "others": true });
    assert_eq!(own.post("devices/out", &sign_out), done());
    assert_eq!(syncs(), [false; 3]);
    let is_in = |browser: &Browser| browser.get("folders").status == 200;
    assert!(is_in(&own) && is_in(&other), "a browser is no device");

    // A device signs out browsers too, but not itself.
    let mut laptop = Laptop::new(&process, "ada");
    laptop.remote.sign_out(PASSWORD, None).unwrap();
    assert!(!is_in(&own) && !is_in(&other));
    laptop.sync(&Batch::new()).unwrap();
}

/// Nobody can guess the password there either, for example with a browser that somebody left open.
#[test]
fn a_password_may_be_tried_ten_times() {
    let folder = empty_folder("password-tries");
    let accounts = folder.join("lagune");
    fs::create_dir(&accounts).unwrap();
    create_account(&accounts, "ada");
    let mut command = Command::new(env!("CARGO_BIN_EXE_lagune-server"));
    command.arg("start").arg(&folder).arg("127.0.0.1:0");
    let process = Process::spawn(command);
    let cookie = login(&process, "ada");
    let change = json!({ "old": "wrong", "new": "a new password" });
    let others = json!({ "password": "wrong", "others": true });
    let factor = json!({ "password": "wrong", "key": "", "code": "" });
    let try_it = |path: &str, body: &Value, from: &str| {
        let headers = [
            APP,
            ADA,
            ("cookie", &*cookie),
            ("content-type", "application/json"),
            ("x-forwarded-for", from),
        ];
        let path = format!("POST /web/{path}");
        ask(&process, &path, &headers, body.to_string().as_bytes())
    };
    for (path, body, from) in [
        ("password", &change, "203.0.113.7"),
        ("browsers/out", &others, "203.0.113.8"),
        ("devices/out", &others, "203.0.113.9"),
        ("second-factor", &factor, "203.0.113.10"),
        ("second-factor/on", &factor, "203.0.113.11"),
        ("second-factor/codes", &factor, "203.0.113.12"),
        ("second-factor/off", &factor, "203.0.113.13"),
    ] {
        for _ in 0..10 {
            assert_eq!(try_it(path, body, from).status, 403, "{path}");
        }
        let answer = try_it(path, body, from);
        assert_eq!(answer.status, 429, "{path}");
        assert_eq!(answer.headers["retry-after"], "600");
    }

    // All of them without an address count as one.
    let laptop = device(&process, "ada");
    for _ in 0..8 {
        assert!(is_denied(laptop.sign_out("wrong", None)));
    }
    let refused = laptop.sign_out(PASSWORD, None).unwrap_err();
    assert!(refused.to_string().contains("429"), "{refused}");
}

/// More than there is on any disk has to stay free.
#[test]
fn uploads_leave_some_of_the_disk_free() {
    let folder = empty_folder("keep-free");
    create_account(&folder, "ada");
    let start = |keep: &str| {
        let mut command = Command::new("env");
        command.arg(format!("{}={keep}", common::KEEP_FREE));
        Process::start_with(command, &folder, "127.0.0.1:0", &[])
    };
    let process = start("0");
    let browser = Browser::new(&process, "ada");
    assert_eq!(browser.upload(&at(1, 0, "file"), b"bytes"), done());
    let mut laptop = Laptop::new(&process, "ada");
    let (cookie, token) = (browser.cookie.clone(), laptop.token);
    drop(process);

    let process = start("1000000000000");
    let browser = Browser {
        process: &process,
        cookie,
        account: "ada".into(),
    };
    laptop.remote = Remote::new(&process.url(), &token);
    let chunks = count_all_chunks(&folder);
    let full = refused(507, "full");
    assert_eq!(browser.upload(&at(2, 0, "new"), b"other"), full);
    let version = after(&browser.seen(), 1);
    assert_eq!(browser.upload(&version, b"other"), full);
    let bytes = some_bytes(3, PART);
    let parts = Parts {
        browser: &browser,
        upload: 3,
        place: at(3, 0, "in parts"),
        size: 2 * PART,
    };
    assert_eq!(parts.send(0, &bytes), Err(full));
    let refused = laptop.remote.put(b"other");
    assert!(matches!(
        refused,
        Err(client::Error::Refused(Refusal::Full))
    ));
    assert_eq!(count_all_chunks(&folder), chunks);
    // An entry in the journal needs space too, if it is about a new content.
    laptop.sync(&Batch::new()).unwrap();
    let edit = laptop.sync(&vec![edit(1, b"bytes")]);
    assert!(matches!(edit, Err(client::Error::Refused(Refusal::Full))));

    // Whoever tidies up needs all of this.
    Browser::new(&process, "ada");
    assert_eq!(browser.post("create", &at(3, 0, "folder")), done());
    let seen = &browser.seen();
    assert_eq!(browser.post("move", &move_to(seen, 1, 3, "moved")), done());
    assert_eq!(browser.bytes(&format!("file/{:032x}", 1)), b"bytes");
    let (status, answer) = browser.ask("delete", &after(seen, 1));
    assert_eq!(status, 200);
    let undelete = json!({ "deletion": answer["deletion"] });
    assert_eq!(browser.post("undelete", &undelete), done());
    laptop.change(&vec![new_folder(4, 0, "from the laptop")]);
}

#[test]
fn the_server_says_whether_it_works() {
    let folder = empty_folder("health");
    create_account(&folder, "ada");
    let process = Process::start(&folder);
    let answer = ask(&process, "GET /health", &[], b"");
    assert_eq!(answer.status, 200);
    assert_eq!(answer.body.unwrap(), b"ok");
    // As if the disk were gone.
    fs::write(folder.join("accounts.sqlite"), "").unwrap();
    let answer = ask(&process, "GET /health", &[], b"");
    assert_eq!(answer.status, 503);
    assert_eq!(answer.body.unwrap(), b"not ready");
}

#[test]
fn files_from_everywhere_are_found() {
    let folder = empty_folder("everywhere");
    create_account(&folder, "ada");
    let process = Process::start(&folder);
    let browser = Browser::new(&process, "ada");
    let mut laptop = Laptop::new(&process, "ada");
    laptop.put(b"bytes");
    laptop.put(b"new");
    let mut batch = vec![
        new_folder(1, 0, "Urlaub"),
        new_folder(2, 1, "Bilder"),
        file(3, 2, "U\u{308}bersicht.TXT", b"bytes"),
        file(4, 2, "Berg.txt", b"bytes"),
        file(5, 0, "gone.txt", b"bytes"),
        new_folder(6, 0, "empty"),
        new_folder(7, 1, "Straßenbahn"),
    ];
    batch.extend((100..160).map(|id| file(id, 6, &format!("many {id}"), b"bytes")));
    batch.push((Op::Delete { id: FileId(5) }, Vec::new()));
    batch.push(edit(3, b"new"));
    // This is no new content.
    batch.push(place_op(4, 1, "Der Berg.txt"));
    laptop.change(&batch);

    let root = browser.folder(0);
    let entries = root["entries"].as_array().unwrap().iter();
    let files: Vec<_> = entries.map(|it| json!([it["name"], it["files"]])).collect();
    assert_eq!(files, [json!(["Urlaub", 2]), json!(["empty", 60])]);

    let recent = browser.json("recent");
    let recent = recent["files"].as_array().unwrap();
    assert_eq!(recent.len(), 50);
    let first = &recent[0];
    assert_eq!(first["path"], "Urlaub/Bilder/U\u{308}bersicht.TXT");
    assert_eq!(first["parent"], format!("{:032x}", 2));
    assert_eq!(first["size"], 3);
    let ids = recent[1..].iter().map(|it| it["id"].as_str().unwrap());
    let ids: Vec<_> = ids
        .map(|id| u128::from_str_radix(id, 16).unwrap())
        .collect();
    assert_eq!(ids, (111..160).rev().collect::<Vec<_>>());

    let found = |text: &str| {
        let found = browser.json(&format!("search?q={text}"));
        let found = found["found"].as_array().unwrap().iter();
        let paths = found.map(|it| it["path"].as_str().unwrap().to_string());
        paths.collect::<Vec<_>>()
    };
    let overview = "Urlaub/Bilder/U\u{308}bersicht.TXT";
    // As one character, as two, and in capitals.
    for text in ["%C3%BCber", "u%CC%88BER", "%C3%9Cbersicht.txt"] {
        assert_eq!(found(text), [overview], "{text}");
    }
    // `ß` and its capital are like `ss`, in the text and in the name.
    for text in ["stras", "STRASSE", "stra%C3%9F", "stra%E1%BA%9Ee"] {
        assert_eq!(found(text), ["Urlaub/Straßenbahn"], "{text}");
    }
    assert_eq!(found("be"), ["Urlaub/Der Berg.txt", overview]);
    assert_eq!(found("berg+x"), [] as [&str; 0]);
    assert_eq!(found("der%20b"), ["Urlaub/Der Berg.txt"]);
    assert_eq!(found("der+b"), ["Urlaub/Der Berg.txt"]);
    assert_eq!(found("bil"), ["Urlaub/Bilder"]);
    assert_eq!(found("gone"), [] as [&str; 0]);
    assert_eq!(found(""), [] as [&str; 0]);
    assert_eq!(found("many").len(), 50);
    assert_eq!(browser.get("search").status, 400);

    // Whoever runs the server can do this meanwhile.
    create_account(&folder, "bob");
    let bob = Browser::new(&process, "bob");
    assert_eq!(bob.json("recent"), json!({ "files": [] }));
    assert_eq!(bob.json("search?q=e"), json!({ "found": [] }));
    assert_eq!(bob.json("devices"), json!({ "devices": [] }));
}

/// The server must not say that a device has everything if it cannot know that.
#[test]
fn a_device_is_only_said_to_be_late() {
    let folder = empty_folder("late-devices");
    create_account(&folder, "ada");
    let mut process = Process::start(&folder);
    let cookie = login(&process, "ada");
    let mut laptop = Laptop::new(&process, "ada");
    let devices = |process: &Process| {
        let browser = Browser {
            process,
            cookie: cookie.clone(),
            account: "ada".into(),
        };
        let devices = browser.json("devices")["devices"].clone();
        // The browser itself syncs nothing.
        assert_eq!(devices.as_array().unwrap().len(), 1);
        assert_eq!(devices[0]["name"], "laptop");
        (devices[0]["seen"].as_i64(), devices[0]["current"].clone())
    };
    assert_eq!(devices(&process), (None, Value::Null));

    let start = now();
    laptop.sync(&Batch::new()).unwrap();
    let (seen, current) = devices(&process);
    assert!((start..=now()).contains(&seen.unwrap()));
    assert_eq!(current, Value::Null);

    let browser = Browser {
        process: &process,
        cookie: cookie.clone(),
        account: "ada".into(),
    };
    assert_eq!(browser.post("create", &at(1, 0, "folder")), done());
    assert_eq!(devices(&process), (seen, false.into()));
    // The first answer says what happened. The next request says that it has arrived.
    laptop.sync(&Batch::new()).unwrap();
    assert_eq!(devices(&process).1, json!(false));
    laptop.sync(&Batch::new()).unwrap();
    assert_eq!(devices(&process).1, Value::Null);

    drop(process);
    process = Process::start(&folder);
    let (later, current) = devices(&process);
    assert_eq!((later, current), (seen, Value::Null));
}

/// Nobody has to do anything when the program gets newer.
#[test]
fn an_account_from_before_the_web_app_works() {
    let folder = empty_folder("before");
    create_account(&folder, "ada");
    let mut process = Process::start(&folder);
    let mut laptop = Laptop::new(&process, "ada");
    laptop.put(b"bytes");
    laptop.change(&vec![file(1, 0, "file", b"bytes")]);
    drop(process);
    for (database, change) in [
        (
            folder.join("accounts.sqlite"),
            "ALTER TABLE devices DROP COLUMN began; ALTER TABLE devices DROP COLUMN heard;
             ALTER TABLE devices DROP COLUMN is_browser;",
        ),
        (
            account(&folder).join("journal.sqlite"),
            "DROP INDEX journal_by_id; ALTER TABLE contents DROP COLUMN size;",
        ),
    ] {
        let database = rusqlite::Connection::open(database).unwrap();
        database.execute_batch(change).unwrap();
    }

    process = Process::start(&folder);
    let browser = Browser::new(&process, "ada");
    let root = browser.folder(0);
    assert_eq!(root["entries"][0]["size"], Value::Null);
    assert!(root["entries"][0]["changed"].is_number());
    assert_eq!(browser.json("devices")["devices"][0]["name"], "laptop");
    let seen = &root["seen"];
    assert_eq!(browser.upload(&after(seen, 1), b"new"), done());
    assert_eq!(browser.folder(0)["entries"][0]["size"], 3);
    // Its token is still good.
    laptop.remote = Remote::new(&process.url(), &laptop.token);
    assert_eq!(laptop.journal().len(), 2);
}

/// "Without a pause of more than a minute" is about what it deleted in the folder. A program that deletes
/// something elsewhere all the time does not make one deletion of a whole day.
#[test]
fn what_a_computer_deleted_hours_before_is_not_a_part() {
    const OTHERS: u128 = 200;
    let folder = empty_folder("undelete-hours");
    create_account(&folder, "ada");
    let process = Process::start(&folder);
    let mut laptop = Laptop::new(&process, "ada");
    laptop.put(b"bytes");
    laptop.change(&vec![
        new_folder(1, 0, "folder"),
        file(2, 1, "old draft", b"bytes"),
        file(3, 1, "final", b"bytes"),
        new_folder(4, 0, "build"),
    ]);
    let others: Batch = (0..OTHERS)
        .map(|number| file(100 + number, 4, &format!("file {number}"), b"bytes"))
        .collect();
    laptop.change(&others);
    let gone = |id| vec![(Op::Delete { id: FileId(id) }, Vec::new())];
    laptop.change(&gone(2));
    for number in 0..OTHERS {
        laptop.change(&gone(100 + number));
    }
    laptop.change(&gone(3));
    laptop.change(&gone(1));
    drop(process);
    // 50 seconds between two deletions, so almost three hours between the draft and the folder.
    let database = account(&folder).join("journal.sqlite");
    let database = rusqlite::Connection::open(database).unwrap();
    let dated = "UPDATE journal SET time = 1000000 + 50 * entry";
    database.execute(dated, ()).unwrap();
    drop(database);

    let process = Process::start(&folder);
    let browser = Browser::new(&process, "ada");
    let whole = json!(["folder", 1, 5, "laptop"]);
    assert_eq!(deleted_folders(&browser), [whole]);
}

/// Wherever the connection breaks, whatever comes twice, late or too early, and also if a second window
/// sends the same one.
#[test]
fn a_file_in_parts_is_that_of_a_device() {
    let folder = empty_folder("parts");
    create_account(&folder, "ada");
    let process = Process::start(&folder);
    let browser = Browser::new(&process, "ada");
    let account = account(&folder);
    let bytes = some_bytes(20, 24_000_000);
    let [first, second] = [20, 21].map(|id| Parts {
        browser: &browser,
        upload: id,
        place: at(id, 0, &format!("file {id}")),
        size: bytes.len(),
    });
    let part = |start: usize| &bytes[start..bytes.len().min(start + PART)];
    let (mut next, mut behind) = (0, 0);
    while next < bytes.len() {
        let broken = part(next);
        if broken.len() > 5_000_000 {
            let (_, some) = broken.split_last().unwrap();
            drop(first.begin(&account, next, broken.len(), some));
            // What was stored of it counts.
            let arrived = first.send(next, b"").unwrap();
            assert!(arrived > next);
            next = arrived;
            assert_eq!(first.send(0, part(0)), Ok(next));
            assert_eq!(first.send(next + 1, part(next + 1)), Ok(next));
        }
        assert_eq!(browser.folder(0)["entries"], json!([]));
        let arrived = first.send(next, part(next)).unwrap();
        assert!(arrived > next);
        next = arrived;
        behind = second.send(behind, part(behind)).unwrap();
    }
    second.send_rest(behind, &bytes);

    for id in [20, 21] {
        assert!(browser.bytes(&format!("file/{id:032x}")) == bytes);
    }
    let chunks: Vec<_> = storage::chunks(&*bytes)
        .map(|chunk| blake3::hash(&chunk.unwrap()))
        .collect();
    let content = Content(blake3::hash(&bytes).into());
    let mut laptop = Laptop::new(&process, "ada");
    let there = laptop.remote.chunks(content).unwrap();
    assert_eq!(there, Some(chunks.clone()));
    assert_eq!(count_chunks(&account), chunks.len());
    assert_eq!(laptop.journal().len(), 2);
}

/// Its user gives it another name, or sees what came in between, and no byte has to come again.
#[test]
fn what_has_arrived_waits_for_its_place() {
    let folder = empty_folder("parts-elsewhere");
    create_account(&folder, "ada");
    let process = Process::start(&folder);
    let browser = Browser::new(&process, "ada");
    let mut laptop = Laptop::new(&process, "ada");
    let account = account(&folder);
    let size = 20_000_000;
    // All of it in one part, during which something happens.
    let send = |parts: &Parts, bytes: &[u8], change: &mut dyn FnMut()| {
        let (first, second) = bytes.split_at(PART);
        let mut stream = parts.begin(&account, 0, size, first);
        change();
        stream.write_all(second).unwrap();
        let mut answer = String::new();
        stream.read_to_string(&mut answer).unwrap();
        answer
    };

    let bytes = some_bytes(20, size);
    let mut parts = Parts {
        browser: &browser,
        upload: 1,
        place: at(20, 0, "name"),
        size,
    };
    let answer = send(&parts, &bytes, &mut || {
        assert_eq!(browser.post("create", &at(1, 0, "name")), done());
    });
    assert!(answer.starts_with("HTTP/1.1 409"), "{answer}");
    assert_eq!(parts.send(size, b""), Err(refused(409, "taken")));
    parts.place = at(20, 0, "other name");
    let chunks = count_chunks(&account);
    // The answer can be lost.
    for _ in 0..2 {
        assert_eq!(parts.send(0, b""), Ok(size));
    }
    assert!(browser.bytes(&format!("file/{:032x}", 20)) == bytes);
    assert_eq!(count_chunks(&account), chunks);
    assert_eq!(laptop.journal().len(), 2);

    let bytes = some_bytes(21, size);
    parts.upload = 2;
    parts.place = after(&browser.seen(), 20);
    let answer = send(&parts, &bytes, &mut || {
        laptop.put(b"theirs");
        laptop.change(&vec![edit(20, b"theirs")]);
    });
    assert!(answer.starts_with("HTTP/1.1 409"), "{answer}");
    assert_eq!(parts.send(size, b""), Err(refused(409, "changed")));
    parts.place = after(&browser.seen(), 20);
    for _ in 0..2 {
        assert_eq!(parts.send(0, b""), Ok(size));
    }
    assert!(browser.bytes(&format!("file/{:032x}", 20)) == bytes);
    assert_eq!(laptop.journal().len(), 4);
}

#[test]
fn an_upload_in_parts_begins_anew_after_a_kill() {
    let folder = empty_folder("parts-kill");
    create_account(&folder, "ada");
    let process = Process::start(&folder);
    let browser = Browser::new(&process, "ada");
    let account = account(&folder);
    let bytes = some_bytes(20, 20_000_000);
    let parts = Parts {
        browser: &browser,
        upload: 1,
        place: at(20, 0, "large"),
        size: bytes.len(),
    };
    let next = parts.send(0, &bytes[..PART]).unwrap();
    let rest = bytes.len() - next;
    let _stream = parts.begin(&account, next, rest, &bytes[next..next + 5_000_000]);
    let (place, cookie) = (parts.place.clone(), browser.cookie.clone());
    drop(process);

    let process = Process::start(&folder);
    let browser = Browser {
        process: &process,
        cookie,
        account: "ada".into(),
    };
    assert_eq!(browser.folder(0)["entries"], json!([]));
    let parts = Parts {
        browser: &browser,
        upload: 1,
        place,
        size: bytes.len(),
    };
    assert_eq!(parts.send(next, &bytes[next..]), Ok(0));
    parts.send_rest(0, &bytes);
    assert!(browser.bytes(&format!("file/{:032x}", 20)) == bytes);
    // What was there already is a part of it now.
    assert_eq!(count_chunks(&account), storage::chunks(&*bytes).count());
}

#[test]
fn only_the_browser_itself_goes_on_and_nothing_stays_after_it() {
    const SIZE: usize = 20_000_000;
    fn of<'a>(browser: &'a Browser<'a>) -> Parts<'a> {
        Parts {
            browser,
            upload: 1,
            place: at(20, 0, "large"),
            size: SIZE,
        }
    }
    let folder = empty_folder("parts-end");
    create_account(&folder, "ada");
    create_account(&folder, "bob");
    let process = Process::start(&folder);
    let ada = Browser::new(&process, "ada");
    let bytes = some_bytes(20, SIZE);
    let next = of(&ada).send(0, &bytes[..PART]).unwrap();
    assert!(next > 0);
    let end = json!({ "upload": format!("{:032x}", 1) });
    for name in ["bob", "ada"] {
        let other = Browser::new(&process, name);
        assert_eq!(of(&other).send(next, &bytes[next..]), Ok(0));
        assert_eq!(other.post("part/end", &end), done());
    }
    assert_eq!(of(&ada).send(next, b""), Ok(next));

    assert_eq!(ada.post("part/end", &end), done());
    assert_eq!(count_all_chunks(&folder), 0);
    assert_eq!(of(&ada).send(next, &bytes[next..]), Ok(0));
    of(&ada).send(0, &bytes[..PART]).unwrap();
    assert!(count_all_chunks(&folder) > 0);
    assert_eq!(ada.post("logout", &Value::Null), done());
    assert_eq!(count_all_chunks(&folder), 0);
    assert_eq!(of(&ada).send(next, &bytes[next..]).unwrap_err().0, 401);
}

#[test]
fn a_part_that_cannot_be_stored_leaves_nothing() {
    let folder = empty_folder("parts-no-space");
    create_account(&folder, "ada");
    let process = Process::start(&folder);
    let browser = Browser::new(&process, "ada");
    let account = account(&folder);
    let bytes = some_bytes(20, 20_000_000);
    let parts = Parts {
        browser: &browser,
        upload: 1,
        place: at(20, 0, "large"),
        size: bytes.len(),
    };
    let next = parts.send(0, &bytes[..PART]).unwrap();
    let unfinished = account.join("unfinished");
    fs::remove_dir_all(&unfinished).unwrap();
    assert_eq!(parts.send(next, &bytes[next..]).unwrap_err().0, 500);
    assert_eq!(count_chunks(&account), 0);

    fs::create_dir(&unfinished).unwrap();
    assert_eq!(parts.send(next, &bytes[next..]), Ok(0));
    parts.send_rest(0, &bytes);
    assert!(browser.bytes(&format!("file/{:032x}", 20)) == bytes);
}
