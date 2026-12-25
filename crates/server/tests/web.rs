//! What a browser gets from the real program. It says itself where a request comes from, in
//! `Sec-Fetch-Site`, so here the tests do.

mod common;

use std::{
    collections::BTreeMap,
    fs,
    io::{Read, Write},
    net::TcpStream,
    path::Path,
    sync::mpsc,
    thread,
    time::Duration,
};

use blake3::Hash;
use client::Remote;
use common::{PASSWORD, Process, create_account, empty_folder};
use engine::{Content, FileId, Kind, Op};
use protocol::Refusal;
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
        (16, 10, &long, b"harmless".into()),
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
    device.sync(1, 0, &batch).unwrap();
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
    let journal = device.sync(1, 0, &Vec::new()).unwrap();
    assert_eq!(journal.len(), 2);

    // A damaged chunk is never bytes, and half a file does not look like a whole one.
    let account = fs::read_dir(&folder).unwrap().find_map(|entry| {
        let path = entry.unwrap().path();
        path.is_dir().then_some(path)
    });
    let name = chunks.last().unwrap().to_string();
    let chunk = account.unwrap().join(&name[..2]).join(&name);
    fs::write(chunk, "damaged").unwrap();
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
    let journal = device(&process, "ada").sync(1, 0, &Vec::new()).unwrap();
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
    let journal = device(&process, "ada").sync(1, 0, &Vec::new()).unwrap();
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
    assert_eq!(laptop.sync(1, 0, &Vec::new()).unwrap(), []);
}
