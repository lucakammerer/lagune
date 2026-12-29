//! Links for people without an account, and whether anybody gets out of what was shared with one.

#[allow(dead_code, reason = "this needs only some of it")]
mod common;
#[path = "common/cursor.rs"]
mod cursor;

use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::{Read, Write},
    net::TcpStream,
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::{AtomicBool, AtomicU64, Ordering},
    thread,
    time::{Duration, SystemTime},
};

use client::Remote;
use common::{PASSWORD, Process, create_account, empty_folder};
use cursor::cursor_after;
use engine::Op;
use protocol::{Batch, Cursor};
use rusqlite::Connection;
use serde_json::{Value, json};
use ureq::{Agent, http::Request};

const APP: (&str, &str) = ("sec-fetch-site", "same-origin");
const JSON: (&str, &str) = ("content-type", "application/json");

/// For [`Guest::from`].
const HERE: &str = "203.0.113.7";

struct Answer {
    status: u16,
    headers: BTreeMap<String, String>,
    body: Vec<u8>,
}

impl Answer {
    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or_default()
    }

    /// The status, and why.
    fn outcome(&self) -> (u16, String) {
        let error = self.json()["error"].as_str().unwrap_or_default().into();
        (self.status, error)
    }

    /// The value of the cookie that it sets.
    fn cookie(&self) -> String {
        let cookie = self.headers["set-cookie"].split(';').next();
        cookie.unwrap().into()
    }
}

/// `what` is for example `GET /share/…`.
fn ask(process: &Process, what: &str, headers: &[(&str, &str)], body: &[u8]) -> Answer {
    try_ask(process, what, headers, body).unwrap()
}

/// Fails if the connection breaks off.
fn try_ask(
    process: &Process,
    what: &str,
    headers: &[(&str, &str)],
    body: &[u8],
) -> Result<Answer, ureq::Error> {
    let (method, path) = what.split_once(' ').unwrap();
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
        agent.run(request.body(()).unwrap())?
    } else {
        agent.run(request.body(body).unwrap())?
    };
    let headers = answer.headers().iter();
    Ok(Answer {
        status: answer.status().into(),
        headers: headers
            .map(|(name, value)| (name.to_string(), value.to_str().unwrap().into()))
            .collect(),
        body: answer.body_mut().read_to_vec()?,
    })
}

fn id(id: u128) -> String {
    format!("{id:032x}")
}

/// Somebody who is signed in with a browser.
struct Owner<'a> {
    process: &'a Process,
    cookie: String,
    name: &'a str,
}

impl<'a> Owner<'a> {
    fn new(process: &'a Process, name: &'a str) -> Self {
        let login = json!({ "name": name, "password": PASSWORD, "device": "browser" }).to_string();
        let answer = ask(process, "POST /web/login", &[APP, JSON], login.as_bytes());
        Self {
            process,
            cookie: answer.cookie(),
            name,
        }
    }

    fn get(&self, path: &str) -> Answer {
        let headers = [APP, ("cookie", &*self.cookie)];
        ask(self.process, &format!("GET /web/{path}"), &headers, b"")
    }

    fn send(&self, path: &str, more: (&str, &str), body: &[u8]) -> Answer {
        let cookie = ("cookie", &*self.cookie);
        let headers = [APP, cookie, ("lagune-account", self.name), more];
        ask(self.process, &format!("POST /web/{path}"), &headers, body)
    }

    fn post(&self, path: &str, body: &Value) -> Answer {
        self.send(path, JSON, body.to_string().as_bytes())
    }

    fn seen(&self) -> Value {
        self.get(&format!("folder/{}", id(0))).json()["seen"].clone()
    }

    fn make_folder(&self, new: u128, parent: u128, name: &str) {
        let place = json!({ "id": id(new), "parent": id(parent), "name": name });
        assert_eq!(self.post("create", &place).status, 200);
    }

    fn upload(&self, new: u128, parent: u128, name: &str, bytes: &[u8]) {
        let place = json!({ "id": id(new), "parent": id(parent), "name": name }).to_string();
        let answer = self.send("upload", ("lagune-file", &place), bytes);
        assert_eq!(answer.status, 200);
    }

    fn relocate(&self, what: u128, parent: u128, name: &str) {
        let place = json!({
            "id": id(what), "parent": id(parent), "name": name, "seen": self.seen()
        });
        assert_eq!(self.post("move", &place).status, 200);
    }

    fn delete(&self, what: u128) -> Value {
        let what = json!({ "id": id(what), "seen": self.seen() });
        let answer = self.post("delete", &what);
        assert_eq!(answer.status, 200);
        answer.json()
    }

    fn share(&self, what: u128) -> Link {
        self.share_with(json!({ "id": id(what), "days": 30 }))
    }

    fn share_with(&self, wish: Value) -> Link {
        let answer = self.post("share", &wish);
        assert_eq!(answer.status, 200, "{:?}", answer.outcome());
        let link = answer.json();
        let text = |name: &str| link[name].as_str().unwrap().to_string();
        Link {
            id: text("id"),
            token: text("token"),
        }
    }

    fn end(&self, link: &Link) {
        let end = self.post("share/end", &json!({ "id": link.id }));
        assert_eq!(end.status, 200);
    }

    fn links(&self) -> Value {
        self.get("shares").json()["links"].clone()
    }
}

struct Link {
    id: String,
    token: String,
}

impl Link {
    fn open(&self, process: &Process) -> Answer {
        self.open_as(process, HERE, &[])
    }

    fn open_as(&self, process: &Process, from: &str, more: &[(&str, &str)]) -> Answer {
        let body = json!({ "token": self.token }).to_string();
        let mut headers = vec![APP, JSON, ("x-forwarded-for", from)];
        headers.extend(more);
        let what = format!("POST /share/{}/open", self.id);
        ask(process, &what, &headers, body.as_bytes())
    }

    fn unlock(&self, process: &Process, from: &str, password: &str) -> Answer {
        let body = json!({ "token": self.token, "password": password }).to_string();
        let headers = [APP, JSON, ("x-forwarded-for", from)];
        let what = format!("POST /share/{}/password", self.id);
        ask(process, &what, &headers, body.as_bytes())
    }

    fn visit<'a>(&self, process: &'a Process) -> Guest<'a> {
        let answer = self.open(process);
        assert_eq!(answer.status, 200, "{:?}", answer.outcome());
        Guest {
            process,
            link: self.id.clone(),
            cookie: answer.cookie(),
            from: HERE,
        }
    }
}

/// Somebody with a link and the cookie for it.
struct Guest<'a> {
    process: &'a Process,
    link: String,
    cookie: String,
    from: &'a str,
}

impl Guest<'_> {
    /// `path` is for example `file/…`.
    fn get(&self, path: &str) -> Answer {
        self.try_get(path).unwrap()
    }

    fn try_get(&self, path: &str) -> Result<Answer, ureq::Error> {
        let cookie = ("cookie", &*self.cookie);
        let headers = [APP, cookie, ("x-forwarded-for", self.from)];
        let what = format!("GET /share/{}/{path}", self.link);
        try_ask(self.process, &what, &headers, b"")
    }

    fn file(&self, what: u128) -> Answer {
        self.get(&format!("file/{}", id(what)))
    }

    fn folder(&self, what: u128) -> Answer {
        self.get(&format!("folder/{}", id(what)))
    }

    /// The names on the way to a folder, and those in it.
    fn names(&self, what: u128) -> [Vec<String>; 2] {
        let answer = self.folder(what);
        assert_eq!(answer.status, 200);
        let folder = answer.json();
        let names = |list: &str| -> Vec<String> {
            let entries = folder[list].as_array().unwrap().iter();
            let names = entries.map(|entry| entry["name"].as_str().unwrap().into());
            names.collect()
        };
        let mut entries = names("entries");
        entries.sort();
        [names("path"), entries]
    }

    /// Whether they get neither a file nor a folder with this id, and hear nothing about why.
    fn gets_nothing(&self, what: u128) -> bool {
        [self.file(what), self.folder(what)]
            .iter()
            .all(|answer| answer.status == 404 && answer.body.is_empty())
    }

    /// A download of which nothing is read yet.
    fn begin(&self, what: u128) -> TcpStream {
        let mut stream = TcpStream::connect(&self.process.address).unwrap();
        let request = format!(
            "GET /share/{}/file/{} HTTP/1.1\r\nHost: cloud\r\nSec-Fetch-Site: same-origin\r\n\
             X-Forwarded-For: {}\r\nCookie: {}\r\nConnection: close\r\n\r\n",
            self.link,
            id(what),
            self.from,
            self.cookie
        );
        stream.write_all(request.as_bytes()).unwrap();
        stream
    }
}

/// Whether the answer begins in this time.
fn begins(stream: &mut TcpStream, within: Duration) -> bool {
    stream.set_read_timeout(Some(within)).unwrap();
    let mut start = [0; 1000];
    let has_begun = stream.read_exact(&mut start).is_ok();
    assert!(!has_begun || start.starts_with(b"HTTP/1.1 200"));
    has_begun
}

/// As it is behind a proxy, with the limits. For ada and bob.
fn start(test: &str) -> (Process, PathBuf) {
    let folder = empty_folder(test);
    let accounts = folder.join("lagune");
    fs::create_dir(&accounts).unwrap();
    create_account(&accounts, "ada");
    create_account(&accounts, "bob");
    (start_again(&folder), folder)
}

fn start_again(folder: &Path) -> Process {
    let mut command = Command::new(env!("CARGO_BIN_EXE_lagune-server"));
    command.arg("start").arg(folder).arg("127.0.0.1:0");
    Process::spawn(command)
}

fn database(folder: &Path) -> Connection {
    Connection::open(folder.join("lagune/accounts.sqlite")).unwrap()
}

/// `Shared` (1) has `inside.txt` (2) and `Below` (3) with `deep.txt` (4). Beside it are `secret.txt` (5)
/// and `Private` (6) with `diary.txt` (7).
fn fill(ada: &Owner) {
    ada.make_folder(1, 0, "Shared");
    ada.upload(2, 1, "inside.txt", b"inside");
    ada.make_folder(3, 1, "Below");
    ada.upload(4, 3, "deep.txt", b"deep");
    ada.upload(5, 0, "secret.txt", b"secret");
    ada.make_folder(6, 0, "Private");
    ada.upload(7, 6, "diary.txt", b"diary");
}

fn now() -> i64 {
    let since = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH);
    since.unwrap().as_secs().cast_signed()
}

/// The journal of a device that asks for all of it.
fn journal(process: &Process, name: &str) -> Vec<(i64, Op)> {
    let (_, token) = client::login(&process.url(), name, PASSWORD, "laptop").unwrap();
    let laptop = Remote::new(&process.url(), &token);
    let mut journal = Vec::new();
    let mut cursor = Cursor::START;
    for number in 1.. {
        let entries = laptop.sync(number, cursor, &Batch::new()).unwrap();
        if entries.is_empty() {
            break;
        }
        cursor = cursor_after(cursor, &entries);
        journal.extend(entries);
    }
    journal
}

#[test]
fn a_visitor_sees_only_what_was_shared() {
    let (process, _) = start("shares-inside");
    let ada = Owner::new(&process, "ada");
    let bob = Owner::new(&process, "bob");
    fill(&ada);
    bob.upload(8, 0, "of bob.txt", b"of bob");
    let after = json!({ "id": id(2), "seen": ada.seen() }).to_string();
    let answer = ada.send("upload", ("lagune-file", &after), b"new");
    assert_eq!(answer.status, 200);

    let link = ada.share(1);
    let answer = link.open(&process);
    assert_eq!(answer.json()["id"], id(1));
    let guest = link.visit(&process);
    assert_eq!(
        guest.names(1),
        [vec!["Shared"], vec!["Below", "inside.txt"]]
    );
    assert_eq!(guest.names(3), [vec!["Shared", "Below"], vec!["deep.txt"]]);
    assert_eq!(guest.file(4).body, b"deep");
    // Never an old version, whatever they ask for.
    for version in ["", "?version=2", "?version=5"] {
        let answer = guest.get(&format!("file/{}{version}", id(2)));
        assert_eq!(answer.body, b"new");
        assert_eq!(answer.headers["content-disposition"], "attachment");
        assert_eq!(answer.headers["content-type"], "application/octet-stream");
    }
    // The root, everything beside it, what is not there, and what is of another account.
    for outside in [0, 5, 6, 7, 8, 99] {
        assert!(guest.gets_nothing(outside), "{outside}");
    }
    assert_eq!(guest.file(3).status, 404);
    assert_eq!(guest.folder(4).status, 404);
    for nonsense in ["file/x", "folder/..", "file/%2e%2e", "folder/1%2f..%2f5"] {
        assert_eq!(guest.get(nonsense).status, 404, "{nonsense}");
    }
    // Nothing else is said, neither about the account nor about what is above.
    let folder = guest.folder(3);
    let names = |value: &Value| {
        let names = value.as_object().unwrap().keys().cloned();
        names.collect::<Vec<_>>()
    };
    assert_eq!(names(&folder.json()), ["entries", "path"]);
    let entry = ["changed", "folder", "id", "name", "size"];
    assert_eq!(names(&folder.json()["entries"][0]), entry);
    for said in [&answer.json(), &folder.json()] {
        let said = said.to_string();
        for secret in ["ada", "Private", "secret", "browser", &id(0)] {
            assert!(!said.contains(secret), "{secret}: {said}");
        }
    }

    // A file alone.
    let guest = ada.share(2).visit(&process);
    assert_eq!(guest.file(2).body, b"new");
    for outside in [0, 1, 3, 4, 5] {
        assert!(guest.gets_nothing(outside), "{outside}");
    }
    assert_eq!(guest.folder(2).status, 404);
}

#[test]
fn what_is_moved_out_is_gone_and_what_is_moved_in_is_there() {
    let (process, _) = start("shares-moved");
    let ada = Owner::new(&process, "ada");
    fill(&ada);
    let link = ada.share(1);
    let guest = link.visit(&process);

    ada.relocate(3, 6, "Below");
    assert!(guest.gets_nothing(3) && guest.gets_nothing(4));
    assert_eq!(guest.names(1)[1], ["inside.txt"]);
    ada.relocate(6, 1, "Private");
    assert_eq!(guest.file(4).body, b"deep");
    assert_eq!(guest.file(7).body, b"diary");
    assert_eq!(guest.names(3)[0], ["Shared", "Private", "Below"]);
    ada.relocate(6, 0, "Private");
    for outside in [3, 4, 6, 7] {
        assert!(guest.gets_nothing(outside), "{outside}");
    }

    // The link is for the folder, wherever it is, and says nothing of where that is.
    ada.relocate(1, 6, "Renamed");
    assert_eq!(guest.names(1), [vec!["Renamed"], vec!["inside.txt"]]);
    assert!(guest.gets_nothing(6) && guest.gets_nothing(7));

    // What was deleted is gone, also with a folder above the link. Whatever comes back is another one.
    let deletion = ada.delete(2);
    assert!(guest.gets_nothing(2));
    assert_eq!(ada.post("undelete", &deletion).status, 200);
    assert!(guest.gets_nothing(2));
    let back = guest.folder(1).json()["entries"][0]["id"].clone();
    let back = back.as_str().unwrap();
    assert_eq!(guest.get(&format!("file/{back}")).body, b"inside");
    let deletion = ada.delete(6);
    let is_over = || {
        let answers = [guest.folder(1), guest.file(2), link.open(&process)];
        answers.iter().all(|answer| answer.status == 401)
            && guest.get(&format!("file/{back}")).status == 401
    };
    assert!(is_over());
    assert_eq!(ada.links()[0]["name"], Value::Null);
    assert_eq!(ada.post("undelete", &deletion).status, 200);
    assert!(is_over());
}

/// Each answer is about one moment, so nobody finds a hole between two of them.
#[test]
fn nobody_gets_out_while_files_are_moved() {
    let (process, _) = start("shares-race");
    let ada = Owner::new(&process, "ada");
    fill(&ada);
    let link = ada.share(1);
    // Even while the folder with the diary is surely outside.
    let (moves, is_done) = (AtomicU64::new(0), AtomicBool::new(false));
    let seen_outside = AtomicU64::new(0);
    thread::scope(|scope| {
        for from in ["203.0.113.1", "203.0.113.2", "203.0.113.3"] {
            let guest = Guest {
                from,
                ..link.visit(&process)
            };
            let (moves, is_done, seen_outside) = (&moves, &is_done, &seen_outside);
            scope.spawn(move || {
                while !is_done.load(Ordering::SeqCst) {
                    let before = moves.load(Ordering::SeqCst);
                    let diary = guest.try_get(&format!("file/{}", id(7)));
                    let (private, secret) = (guest.folder(6), guest.file(5));
                    let list = guest.folder(1);
                    let is_same = moves.load(Ordering::SeqCst) == before;
                    assert_eq!(secret.status, 404);
                    assert_eq!(list.status, 200);
                    if is_same && before.is_multiple_of(2) {
                        assert_eq!(diary.unwrap().status, 404);
                        assert_eq!(private.status, 404);
                        assert!(!list.json().to_string().contains("Private"));
                        seen_outside.fetch_add(1, Ordering::SeqCst);
                    } else if let Ok(diary) = diary {
                        // Otherwise it was moved out after its download had begun, which ends that.
                        match diary.status {
                            200 => assert_eq!(diary.body, b"diary"),
                            status => assert_eq!(status, 404),
                        }
                    }
                }
            });
        }
        for _ in 0..30 {
            moves.fetch_add(1, Ordering::SeqCst);
            ada.relocate(6, 1, "Private");
            ada.relocate(6, 0, "Private");
            moves.fetch_add(1, Ordering::SeqCst);
            thread::sleep(Duration::from_millis(50));
        }
        is_done.store(true, Ordering::SeqCst);
    });
    assert!(seen_outside.load(Ordering::SeqCst) > 0);
}

#[test]
fn a_visitor_changes_nothing() {
    let (process, _) = start("shares-read-only");
    let ada = Owner::new(&process, "ada");
    fill(&ada);
    let link = ada.share(1);
    let guest = link.visit(&process);
    let before = journal(&process, "ada");
    let links = ada.links();

    let (_, pass) = guest.cookie.split_once('=').unwrap();
    let place = json!({ "id": id(20), "parent": id(1), "name": "new" }).to_string();
    let part = json!({ "upload": id(21), "start": 0, "size": 5 }).to_string();
    let body = json!({
        "id": id(2), "parent": id(1), "name": "new", "seen": ada.seen(), "days": 30, "others": true,
        "password": PASSWORD, "old": PASSWORD, "new": "another password", "deletion": ada.seen(),
        "path": "Shared/inside.txt", "version": 2, "upload": id(21)
    });
    // As it is, and in place of what somebody has who is signed in.
    let cookies = [
        ("198.51.100.1", guest.cookie.clone()),
        ("198.51.100.2", format!("__Host-token={pass}")),
        ("198.51.100.3", format!("__Host-token={}", link.token)),
    ];
    for (from, cookie) in &cookies {
        let headers = [
            APP,
            JSON,
            ("x-forwarded-for", *from),
            ("cookie", &**cookie),
            ("lagune-account", "ada"),
            ("lagune-file", &*place),
            ("lagune-part", &*part),
        ];
        for path in [
            "upload",
            "part",
            "part/end",
            "create",
            "move",
            "delete",
            "restore",
            "undelete",
            "logout",
            "browsers/out",
            "devices/out",
            "password",
            "share",
            "share/end",
        ] {
            let what = format!("POST /web/{path}");
            let answer = ask(&process, &what, &headers, body.to_string().as_bytes());
            assert_eq!(answer.status, 401, "{path}");
        }
        for path in [
            &*format!("folder/{}", id(1)),
            &*format!("file/{}", id(2)),
            &*format!("versions/{}", id(2)),
            "folders",
            "deleted",
            "recent",
            "search?q=e",
            "devices",
            "browsers",
            "shares",
        ] {
            let answer = ask(&process, &format!("GET /web/{path}"), &headers, b"");
            assert_eq!(answer.status, 401, "{path}");
        }
        let page = ask(&process, "GET /", &headers, b"");
        assert!(!String::from_utf8(page.body).unwrap().contains("Shared"));
        // The addresses of the link know only two questions.
        for path in ["file", "folder"] {
            for method in ["POST", "PUT"] {
                let what = format!("{method} /share/{}/{path}/{}", link.id, id(2));
                assert_eq!(ask(&process, &what, &headers, b"x").status, 405, "{what}");
            }
        }
    }
    for token in [pass, &link.token] {
        let token = blake3::Hash::from_hex(token).unwrap();
        let device = Remote::new(&process.url(), token.as_bytes());
        assert!(device.sync(1, Cursor::START, &Batch::new()).is_err());
        assert!(device.put(b"bytes").is_err());
        assert!(device.signed_in().is_err());
    }
    assert_eq!(journal(&process, "ada"), before);
    assert_eq!(ada.links(), links);
    let browsers = &ada.get("browsers").json()["browsers"];
    assert_eq!(browsers.as_array().unwrap().len(), 1);
}

/// Only the page of the link itself, and nothing that somebody else could show, keep or list.
#[test]
fn the_page_of_a_link_is_as_strict_as_the_app() {
    let (process, _) = start("shares-page");
    let ada = Owner::new(&process, "ada");
    fill(&ada);
    let link = ada.share(1);
    let guest = link.visit(&process);

    let page = |link: &str| ask(&process, &format!("GET /share/{link}/"), &[], b"");
    let real = page(&link.id);
    assert_eq!(real.status, 200);
    assert!(!real.headers.contains_key("set-cookie"));
    let none = page("0123456789abcdef");
    assert!(
        real.body == none.body,
        "the page knows whether there is one"
    );
    let app = ask(&process, "GET /", &[], b"");
    for header in ["content-security-policy", "referrer-policy"] {
        assert_eq!(real.headers[header], app.headers[header]);
    }
    for answer in [real, link.open(&process), guest.folder(1), guest.file(2)] {
        assert_eq!(answer.headers["x-robots-tag"], "noindex");
        assert_eq!(answer.headers["cache-control"], "no-store");
        assert_eq!(answer.headers["referrer-policy"], "no-referrer");
        assert_eq!(answer.headers["x-content-type-options"], "nosniff");
        let policy = &answer.headers["content-security-policy"];
        assert!(policy.contains("frame-ancestors 'none'"), "{policy}");
    }
    let cookie = &link.open(&process).headers["set-cookie"];
    let path = format!(
        "; Path=/share/{}/; Secure; HttpOnly; SameSite=Strict",
        link.id
    );
    assert!(cookie.starts_with("__Secure-lagune-link=") && cookie.ends_with(&path));
    assert!(!cookie.contains(&link.token));

    let opened = json!({ "token": link.token }).to_string();
    for from in [None, Some("none"), Some("same-site"), Some("cross-site")] {
        for what in ["POST open", "POST password", "GET folder", "GET file"] {
            let (method, what) = what.split_once(' ').unwrap();
            let what = match method {
                "GET" => format!("GET /share/{}/{what}/{}", link.id, id(1)),
                _ => format!("POST /share/{}/{what}", link.id),
            };
            let mut headers = vec![JSON, ("cookie", &*guest.cookie), ("host", "files.example")];
            headers.extend(from.map(|from| ("sec-fetch-site", from)));
            let answer = ask(&process, &what, &headers, opened.as_bytes());
            assert_eq!(answer.status, 403, "{what} {from:?}");
        }
    }
}

/// Whatever was wrong or is over, nobody can tell which of these it is.
#[test]
fn a_link_that_is_over_looks_like_one_that_never_was() {
    let (process, folder) = start("shares-over");
    let ada = Owner::new(&process, "ada");
    fill(&ada);
    let [ended, expired, deleted, locked, other] = [1, 1, 7, 1, 1].map(|item| ada.share(item));
    let mut guests: Vec<_> = [&ended, &expired, &deleted, &locked]
        .iter()
        .map(|link| link.visit(&process))
        .collect();
    let sql = "UPDATE shares SET ends = ?1 WHERE share = ?2";
    let number = |link: &Link| u64::from_str_radix(&link.id, 16).unwrap().cast_signed();
    let database = database(&folder);
    // To the second, although this one is answered with a password otherwise.
    let ends = now() + 3;
    let with_password = ada.share_with(json!({ "id": id(1), "days": 1, "password": PASSWORD }));
    for link in [&locked, &with_password] {
        assert_eq!(database.execute(sql, (ends, number(link))).unwrap(), 1);
    }
    loop {
        let before = now();
        let answers = [
            guests[3].folder(1),
            guests[3].file(2),
            locked.open(&process),
        ];
        let statuses = answers.map(|answer| answer.status);
        let password = with_password.open(&process).status;
        if now() < ends {
            assert_eq!((statuses, password), ([200; 3], 403));
        }
        if before >= ends {
            assert_eq!((statuses, password), ([401; 3], 401));
            break;
        }
        thread::sleep(Duration::from_millis(100));
    }

    ada.end(&ended);
    database.execute(sql, (now(), number(&expired))).unwrap();
    ada.delete(7);
    let never = Link {
        id: "0123456789abcdef".into(),
        token: ended.token.clone(),
    };
    let wrong = Link {
        id: other.id,
        token: ended.token.clone(),
    };
    let nonsense = Link {
        id: "nonsense".into(),
        token: "nonsense".into(),
    };
    for link in [&never, &wrong, &nonsense] {
        guests.push(Guest {
            process: &process,
            link: link.id.clone(),
            cookie: guests[0].cookie.clone(),
            from: HERE,
        });
    }
    let plain = |mut answer: Answer| {
        answer.headers.remove("date");
        (answer.status, answer.headers, answer.body)
    };
    let expected = plain(never.open(&process));
    assert_eq!((expected.0, &*expected.2), (401, &b""[..]));
    let links = [
        &never,
        &wrong,
        &nonsense,
        &ended,
        &expired,
        &deleted,
        &locked,
        &with_password,
    ];
    for link in &links {
        assert_eq!(plain(link.open(&process)), expected, "{}", link.id);
    }
    // Each of these is a try, and there are only ten.
    for link in links {
        let answer = link.unlock(&process, HERE, PASSWORD);
        assert_eq!(plain(answer), expected, "{}", link.id);
    }
    for guest in &guests {
        assert_eq!(plain(guest.folder(1)), expected, "{}", guest.link);
        assert_eq!(plain(guest.file(2)), expected, "{}", guest.link);
        assert_eq!(plain(guest.file(99)), expected, "{}", guest.link);
    }
}

#[test]
fn a_link_with_a_password_needs_it() {
    let (process, _) = start("shares-password");
    let ada = Owner::new(&process, "ada");
    fill(&ada);
    let wish = |password: &str| json!({ "id": id(1), "days": 7, "password": password });
    let short = ada.post("share", &wish("elf Zeichen"));
    assert_eq!(short.outcome(), (400, "short".into()));
    let password = "zwölf Zeiche";
    let link = ada.share_with(wish(password));
    let other = ada.share(1).visit(&process);

    let refused = (403, "password".to_string());
    let answer = link.open(&process);
    assert_eq!(answer.outcome(), refused);
    assert!(!answer.headers.contains_key("set-cookie"));
    let answer = link.unlock(&process, HERE, PASSWORD);
    assert_eq!(answer.outcome(), refused);
    assert!(!answer.headers.contains_key("set-cookie"));
    // Neither the token nor what another link gave out is worth anything.
    for cookie in [
        format!("__Secure-lagune-link={}", link.token),
        other.cookie.clone(),
    ] {
        let guest = Guest {
            process: &process,
            link: link.id.clone(),
            cookie: cookie.clone(),
            from: HERE,
        };
        assert_eq!(guest.folder(1).status, 401);
        let answer = link.open_as(&process, HERE, &[("cookie", &*cookie)]);
        assert_eq!(answer.outcome(), refused);
    }

    let answer = link.unlock(&process, HERE, password);
    assert_eq!(answer.status, 200);
    let cookie = answer.cookie();
    let guest = Guest {
        process: &process,
        link: link.id.clone(),
        cookie: cookie.clone(),
        from: HERE,
    };
    assert_eq!(guest.file(2).body, b"inside");
    // When the page is loaded again, nobody has to type it once more.
    let answer = link.open_as(&process, HERE, &[("cookie", &*cookie)]);
    assert_eq!(answer.status, 200);
    let links = ada.links();
    let links = links.as_array().unwrap().iter();
    let mut links: Vec<_> = links.map(|it| it["password"].as_bool().unwrap()).collect();
    links.sort();
    assert_eq!(links, [false, true]);
}

/// Neither way round, although both are for the same address.
#[test]
fn who_guesses_at_links_can_still_sign_in() {
    let (process, _) = start("shares-guesses");
    let ada = Owner::new(&process, "ada");
    fill(&ada);
    let locked = ada.share_with(json!({ "id": id(1), "days": 7, "password": PASSWORD }));
    let open = ada.share(1);
    let sign_in = |from: &str, password: &str| {
        let login = json!({ "name": "ada", "password": password, "device": "x" }).to_string();
        let headers = [APP, JSON, ("x-forwarded-for", from)];
        ask(&process, "POST /web/login", &headers, login.as_bytes()).status
    };

    let guesser = "198.51.100.1";
    for _ in 0..10 {
        let guess = locked.unlock(&process, guesser, "a wrong password");
        assert_eq!(guess.status, 403);
    }
    let answer = locked.unlock(&process, guesser, PASSWORD);
    assert_eq!(answer.status, 429);
    assert_eq!(answer.headers["retry-after"], "600");
    assert_eq!(sign_in(guesser, PASSWORD), 200);
    assert_eq!(open.open_as(&process, guesser, &[]).status, 200);
    assert_eq!(locked.unlock(&process, HERE, PASSWORD).status, 200);

    let guesser = "198.51.100.2";
    for _ in 0..10 {
        assert_eq!(sign_in(guesser, "a wrong password"), 401);
    }
    assert_eq!(sign_in(guesser, PASSWORD), 429);
    assert_eq!(locked.unlock(&process, guesser, PASSWORD).status, 200);

    // Links that are none count, and those that are right do not, however many people have one address.
    let (guesser, office) = ("198.51.100.3", "198.51.100.4");
    let wrong = Link {
        id: open.id.clone(),
        token: locked.token.clone(),
    };
    for _ in 0..100 {
        assert_eq!(wrong.open_as(&process, guesser, &[]).status, 401);
        assert_eq!(open.open_as(&process, office, &[]).status, 200);
    }
    assert_eq!(wrong.open_as(&process, guesser, &[]).status, 429);
    assert_eq!(open.open_as(&process, office, &[]).status, 200);
    assert_eq!(sign_in(guesser, PASSWORD), 200);
}

/// Whoever has a link and reads slowly takes places only from other visitors.
#[test]
fn visitors_hold_up_no_account_and_an_end_is_an_end() {
    let (process, _) = start("shares-downloads");
    let ada = Owner::new(&process, "ada");
    fill(&ada);
    // Much more than the system keeps for a connection.
    let (chunk, count) = (vec![7; 4 * 1024 * 1024], 8);
    let whole = chunk.repeat(count);
    ada.upload(9, 1, "large", &whole);
    let link = ada.share(1);
    let [one, two, three] = ["203.0.113.1", "203.0.113.2", "203.0.113.3"].map(|from| Guest {
        from,
        ..link.visit(&process)
    });
    let (soon, later) = (Duration::from_secs(1), Duration::from_secs(20));
    let begin = |guest: &Guest| {
        let mut stream = guest.begin(9);
        assert!(begins(&mut stream, later));
        stream
    };

    // So many for each address, and so many for the link.
    let mut of_one: Vec<_> = (0..4).map(|_| begin(&one)).collect();
    let mut fifth = one.begin(9);
    assert!(!begins(&mut fifth, soon));
    let _of_two: Vec<_> = (0..4).map(|_| begin(&two)).collect();
    of_one.pop();
    assert!(begins(&mut fifth, later));
    let mut waiting = three.begin(9);
    assert!(!begins(&mut waiting, soon));

    assert_eq!(three.names(1)[1].len(), 3);
    assert_eq!(ada.get(&format!("file/{}", id(5))).body, b"secret");
    ada.upload(10, 0, "meanwhile", b"bytes");
    assert_eq!(journal(&process, "ada").len(), 9);
    assert_eq!(ada.share(5).visit(&process).file(5).body, b"secret");

    ada.end(&link);
    let mut rest = Vec::new();
    let _ = fifth.read_to_end(&mut rest);
    assert!(rest.len() < whole.len(), "they got everything");
    assert!(!rest.ends_with(b"\r\n0\r\n\r\n"), "it looks whole");
    assert_eq!(three.folder(1).status, 401);
}

#[test]
fn links_belong_to_their_account() {
    let (process, folder) = start("shares-owners");
    let ada = Owner::new(&process, "ada");
    let bob = Owner::new(&process, "bob");
    fill(&ada);
    let wish = |what: u128, days: i64| json!({ "id": id(what), "days": days });
    assert_eq!(bob.post("share", &wish(1, 30)).status, 404);
    // Not everything, and nothing that is not there.
    for nothing in [0, 99] {
        assert_eq!(ada.post("share", &wish(nothing, 30)).status, 404);
    }
    for days in [-1, 0, 366, i64::MAX] {
        assert_eq!(ada.post("share", &wish(1, days)).status, 400, "{days}");
    }

    let link = ada.share_with(wish(1, 365));
    let guest = link.visit(&process);
    bob.end(&link);
    assert_eq!(bob.links(), json!([]));
    let links = ada.links();
    let [only] = &links.as_array().unwrap()[..] else {
        panic!("{links}");
    };
    assert_eq!(
        (&only["id"], &only["name"]),
        (&json!(link.id), &json!("Shared"))
    );
    let left = only["ends"].as_i64().unwrap() - now();
    assert!((364 * 86_400..=365 * 86_400).contains(&left));
    assert!(!links.to_string().contains(&link.token));

    // They stay when others are signed out, and with a new password.
    let new = json!({ "old": PASSWORD, "new": "another password", "devices": true });
    assert_eq!(ada.post("password", &new).status, 200);
    assert_eq!(guest.file(2).status, 200);

    for _ in 1..100 {
        ada.share(2);
    }
    let one_more = ada.post("share", &wish(2, 30));
    assert_eq!(one_more.outcome(), (409, "links".into()));
    bob.upload(8, 0, "of bob.txt", b"of bob");
    bob.share(8);
    ada.end(&link);
    assert_eq!(guest.file(2).status, 401);
    ada.share(2);

    // Nobody can delete an account yet, but if somebody does, nothing of it stays.
    let database = database(&folder);
    let count = || -> i64 {
        let sql = "SELECT count(*) FROM shares";
        database.query_row(sql, (), |row| row.get(0)).unwrap()
    };
    assert_eq!(count(), 101);
    let sql = "DELETE FROM devices; DELETE FROM accounts WHERE name = 'ada'";
    database.execute_batch(sql).unwrap();
    assert_eq!(count(), 1);
}

#[test]
fn links_survive_a_restart_and_come_back_with_a_backup() {
    let (mut process, folder) = start("shares-restart");
    // As version 0.1.0 has left it, and then 0.1.1.
    for older in [
        "DROP TABLE shares; ALTER TABLE devices DROP COLUMN began;
         DROP TRIGGER sign_out; DROP TABLE signed_out;",
        "DROP TABLE shares;",
    ] {
        drop(process);
        database(&folder).execute_batch(older).unwrap();
        process = start_again(&folder);
        let ada = Owner::new(&process, "ada");
        if ada.get(&format!("folder/{}", id(1))).status == 404 {
            fill(&ada);
        }
        assert_eq!(ada.share(1).visit(&process).file(2).body, b"inside");
    }
    let link = Owner::new(&process, "ada").share(1);
    let cookie = link.visit(&process).cookie;
    drop(process);

    // A killed server leaves both.
    let files = ["accounts.sqlite", "accounts.sqlite-wal"].map(|name| {
        let file = folder.join("lagune").join(name);
        (fs::read(&file).unwrap(), file)
    });
    let process = start_again(&folder);
    let inside = |process: &Process| {
        let (link, cookie) = (link.id.clone(), cookie.clone());
        let guest = Guest {
            process,
            link,
            cookie,
            from: HERE,
        };
        guest.file(2)
    };
    assert_eq!(inside(&process).body, b"inside");
    Owner::new(&process, "ada").end(&link);
    assert_eq!(inside(&process).status, 401);
    drop(process);

    // The one from then counts again, so its owner has to end it once more.
    fs::remove_file(folder.join("lagune/accounts.sqlite-shm")).unwrap();
    for (bytes, file) in files {
        fs::write(file, bytes).unwrap();
    }
    let process = start_again(&folder);
    assert_eq!(inside(&process).body, b"inside");
    let ada = Owner::new(&process, "ada");
    assert_eq!(ada.links().as_array().unwrap().len(), 2);
    ada.end(&link);
    assert_eq!(inside(&process).status, 401);
}

#[test]
fn the_log_says_that_there_is_a_link_and_not_which() {
    let (process, folder) = start("shares-log");
    drop(process);
    let log = folder.with_extension("txt");
    let mut command = Command::new(env!("CARGO_BIN_EXE_lagune-server"));
    command.arg("start").arg(&folder).arg("127.0.0.1:0");
    command.stderr(File::create(&log).unwrap());
    let process = Process::spawn(command);
    let ada = Owner::new(&process, "ada");
    fill(&ada);
    let link = ada.share_with(json!({ "id": id(1), "days": 7, "password": PASSWORD }));
    link.open(&process);
    link.unlock(&process, HERE, "a wrong password");
    link.unlock(&process, HERE, PASSWORD);
    ada.end(&link);
    ada.end(&link);
    let said = fs::read_to_string(&log).unwrap();
    let said: Vec<_> = said.lines().skip(1).collect();
    let expected = ["made", "ended"].map(|what| format!("link {what}: \"ada\" {}", link.id));
    assert_eq!(said, expected);
}

/// Everybody can write there, so a link would be a place for the files of strangers.
#[test]
fn there_are_no_links_in_the_demo() {
    let mut command = Command::new(env!("CARGO_BIN_EXE_lagune-server"));
    command.arg("site").arg(empty_folder("shares-demo"));
    command.arg("127.0.0.1:0");
    let process = Process::spawn(command);
    for what in [
        "GET /share/0123456789abcdef/",
        "POST /share/0123456789abcdef/open",
        "GET /web/shares",
        "GET /demo/web/shares",
        "POST /demo/web/share",
    ] {
        assert_eq!(
            ask(&process, what, &[APP, JSON], b"{}").status,
            404,
            "{what}"
        );
    }
}
