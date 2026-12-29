//! `site`: the website, and the demo that everybody can change without an account.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{Read, Write, stdout},
    net::TcpStream,
    os::unix::fs::symlink,
    path::{Path, PathBuf},
    process::Command,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant, SystemTime},
};

use common::{Process, empty_folder};
use serde_json::{Value, json};
use server::{Limits, Space, serve_site};
use ureq::{Agent, http::Request};

#[allow(dead_code, reason = "this needs only some of it")]
mod common;

const ROOT: &str = "00000000000000000000000000000000";
const DAY: i64 = 24 * 60 * 60;
const LONG: Duration = Duration::from_secs(30);

type Headers<'a> = &'a [(&'a str, &'a str)];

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
}

/// Through the proxy, from somebody at the address `from`.
fn ask(address: &str, from: &str, what: &str, headers: Headers, body: &[u8]) -> Answer {
    let (method, path) = what.split_once(' ').unwrap();
    let mut request = Request::builder()
        .method(method)
        .uri(format!("http://{address}{path}"))
        .header("host", "lagune.example")
        .header("x-forwarded-proto", "https")
        .header("x-forwarded-for", from);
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
            .read_to_vec()
            .unwrap(),
    }
}

/// The server in this process, so that a test can choose the limits. It runs until the last test ends.
fn start(test: &str, limits: Limits, space: Space) -> (String, PathBuf) {
    let folder = empty_folder(test);
    let (sender, address) = mpsc::channel();
    let same = folder.clone();
    thread::spawn(move || {
        let ready = |address| sender.send(address).unwrap();
        serve_site(&same, "127.0.0.1:0", limits, space, ready).unwrap();
    });
    (address.recv().unwrap().to_string(), folder)
}

/// The program itself.
fn site(folder: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_lagune-server"));
    command.arg("site").arg(folder).arg("127.0.0.1:0");
    command
}

/// The names of what is there for the visitors who changed something.
fn copies(folder: &Path) -> Vec<String> {
    let names = fs::read_dir(folder.join("demo-copies")).unwrap();
    let names = names.map(|it| it.unwrap().file_name().into_string().unwrap());
    names
        .filter(|it| it.starts_with("copy-") || it.starts_with("gone-"))
        .collect()
}

fn wait_until(what: &str, mut is_so: impl FnMut() -> bool) {
    let start = Instant::now();
    while !is_so() {
        assert!(start.elapsed() < LONG, "{what}");
        thread::sleep(Duration::from_millis(20));
    }
}

struct Visitor<'a> {
    address: &'a str,
    from: String,
    cookie: String,
    /// What the page had with it.
    start: Value,
}

const APP: (&str, &str) = ("sec-fetch-site", "same-origin");
const DEMO: (&str, &str) = ("lagune-account", "demo");

impl<'a> Visitor<'a> {
    fn new(address: &'a str, from: &str) -> Self {
        let answer = ask(address, from, "GET /demo/", &[], b"");
        assert_eq!(answer.status, 200, "{}", answer.outcome().1);
        let page = String::from_utf8(answer.body).unwrap();
        let (_, start) = page.split_once("id=\"start\">").unwrap();
        let (start, _) = start.split_once("</script>").unwrap();
        let cookie = &answer.headers["set-cookie"];
        Self {
            address,
            from: from.into(),
            cookie: cookie.split(';').next().unwrap().into(),
            start: serde_json::from_str(start).unwrap(),
        }
    }

    fn ask(&self, what: &str, headers: Headers, body: &[u8]) -> Answer {
        let own = [APP, DEMO, ("cookie", &*self.cookie)];
        let headers = [&own[..], headers].concat();
        ask(self.address, &self.from, what, &headers, body)
    }

    fn get(&self, path: &str) -> Answer {
        self.ask(&format!("GET /demo/web/{path}"), &[], b"")
    }

    fn json(&self, path: &str) -> Value {
        let answer = self.get(path);
        assert_eq!(answer.status, 200, "{path}");
        answer.json()
    }

    fn post(&self, path: &str, body: &Value) -> (u16, String) {
        let headers = [("content-type", "application/json")];
        let what = format!("POST /demo/web/{path}");
        self.ask(&what, &headers, body.to_string().as_bytes())
            .outcome()
    }

    fn upload(&self, id: u128, name: &str, bytes: &[u8]) -> (u16, String) {
        let place = at(id, name).to_string();
        self.ask("POST /demo/web/upload", &[("lagune-file", &place)], bytes)
            .outcome()
    }

    fn folder(&self, id: u128) -> (u16, String) {
        self.post("create", &at(id, &format!("folder {id}")))
    }

    fn names(&self) -> BTreeSet<String> {
        let root = self.json(&format!("folder/{ROOT}"));
        let entries = root["entries"].as_array().unwrap().iter();
        entries
            .map(|it| it["name"].as_str().unwrap().into())
            .collect()
    }
}

fn at(id: u128, name: &str) -> Value {
    json!({ "id": format!("{id:032x}"), "parent": ROOT, "name": name })
}

fn done() -> (u16, String) {
    (200, String::new())
}

fn refused(status: u16, why: &str) -> (u16, String) {
    (status, why.into())
}

fn now() -> i64 {
    let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH);
    now.unwrap().as_secs().cast_signed()
}

/// What `demo` leads to: the files that are there in the end with their last bytes, and those that a device
/// has deleted.
fn samples() -> (BTreeMap<String, Vec<u8>>, BTreeSet<String>) {
    fn visit(folder: &Path, within: &str, files: &mut Vec<(String, Vec<u8>)>) {
        let entries = fs::read_dir(folder).unwrap();
        let mut entries: Vec<_> = entries.map(|it| it.unwrap().path()).collect();
        entries.sort();
        for path in entries {
            let name = path.file_name().unwrap().to_str().unwrap();
            if path.is_dir() {
                visit(&path, &format!("{within}{name}/"), files);
            } else if !name.starts_with('.') {
                files.push((format!("{within}{name}"), fs::read(&path).unwrap()));
            }
        }
    }
    let mut files = Vec::new();
    let demo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../demo");
    visit(&demo, "", &mut files);
    let (mut there, mut deleted) = (BTreeMap::new(), BTreeSet::new());
    for (path, bytes) in files {
        // The first folder is the device. Beside those is only where the files are from.
        let Some((_, path)) = path.split_once('/') else {
            continue;
        };
        if bytes.is_empty() {
            assert!(there.remove(path).is_some());
            deleted.insert(path.to_string());
        } else {
            there.insert(path.to_string(), bytes);
        }
    }
    (there, deleted)
}

#[test]
fn everybody_sees_the_samples_as_if_they_were_from_today() {
    let (address, folder) = start("site-samples", Limits::default(), Space::default());
    let visitor = Visitor::new(&address, "203.0.113.7");
    let start = &visitor.start;
    assert_eq!(start["demo"], true);
    assert_eq!(start["account"], "demo");
    assert!((3590..=3600).contains(&(start["until"].as_i64().unwrap() - now())));
    assert_eq!(start["root"], visitor.json(&format!("folder/{ROOT}")));
    assert_eq!(start["folders"], visitor.json("folders"));

    let (expected, expected_deleted) = samples();
    let mut times = Vec::new();
    let mut found = BTreeMap::new();
    let mut folders = vec![(ROOT.to_string(), String::new())];
    let mut histories = 0;
    while let Some((id, within)) = folders.pop() {
        let list = visitor.json(&format!("folder/{id}"));
        for entry in list["entries"].as_array().unwrap() {
            let id = entry["id"].as_str().unwrap();
            let path = format!("{within}{}", entry["name"].as_str().unwrap());
            times.push(entry["changed"].as_i64().unwrap());
            if entry["folder"] == true {
                folders.push((id.into(), format!("{path}/")));
                continue;
            }
            let answer = visitor.get(&format!("file/{id}"));
            assert_eq!(answer.status, 200);
            let versions = visitor.json(&format!("versions/{id}"));
            let versions = versions["versions"].as_array().unwrap();
            let own: Vec<_> = versions
                .iter()
                .map(|it| {
                    // From a computer with a name.
                    assert!(it["device"].as_str().is_some_and(|it| !it.is_empty()));
                    it["changed"].as_i64().unwrap()
                })
                .collect();
            assert!(own.is_sorted_by(|newer, older| newer > older), "{own:?}");
            histories += usize::from(own.len() > 1);
            times.extend(own);
            found.insert(path, answer.body);
        }
    }
    assert!(found == expected, "{:?}", found.keys());
    assert!(histories > 0);
    let deleted = visitor.json("deleted");
    let deleted = deleted["files"].as_array().unwrap().iter();
    let deleted: BTreeSet<_> = deleted
        .map(|it| {
            times.push(it["changed"].as_i64().unwrap());
            it["path"].as_str().unwrap().to_string()
        })
        .collect();
    assert_eq!(deleted, expected_deleted);
    // Nothing is from the future, the last change was today, and the first one a while ago.
    let ages: Vec<_> = times.iter().map(|time| now() - time).collect();
    let (newest, oldest) = (ages.iter().min().unwrap(), ages.iter().max().unwrap());
    assert!((40 * 60..60 * 60).contains(newest), "{newest}");
    assert!((50 * DAY..60 * DAY).contains(oldest), "{oldest}");
    // To look at it leaves nothing.
    assert_eq!(copies(&folder), [] as [&str; 0]);
}

#[test]
fn two_visitors_do_not_see_each_other() {
    let (address, folder) = start("site-two", Limits::default(), Space::default());
    let [one, other] = [(); 2].map(|()| Visitor::new(&address, "203.0.113.7"));
    let samples = one.names();
    assert_eq!(one.upload(1, "mine.txt", b"secret"), done());
    assert_eq!(copies(&folder).len(), 1);
    assert_eq!(other.names(), samples);
    assert_eq!(other.upload(2, "other.txt", b"theirs"), done());

    let with = |name: &str| {
        let mut names = samples.clone();
        names.insert(name.into());
        names
    };
    assert_eq!(one.names(), with("mine.txt"));
    assert_eq!(other.names(), with("other.txt"));
    let mine = format!("file/{:032x}", 1);
    assert_eq!(one.get(&mine).body, b"secret");
    assert_eq!(other.get(&mine).status, 404);
    // A sample too, which both have.
    let sample = &one.start["root"]["entries"][0];
    let seen = |visitor: &Visitor| visitor.json(&format!("folder/{ROOT}"))["seen"].clone();
    let delete = |visitor: &Visitor, id: &Value| {
        visitor.post("delete", &json!({ "id": id, "seen": seen(visitor) }))
    };
    assert_eq!(delete(&one, &sample["id"]), done());
    let name = sample["name"].as_str().unwrap();
    assert!(!one.names().contains(name) && other.names().contains(name));
    assert_eq!(
        delete(&other, &json!(format!("{:032x}", 1))),
        refused(404, "")
    );
    // The files themselves are shared, and whoever comes later has all of them.
    let third = Visitor::new(&address, "203.0.113.8");
    assert_eq!(third.names(), samples);

    // Nobody else on the computer of the server can look into it.
    let copies = folder.join("demo-copies");
    let mode = std::os::unix::fs::PermissionsExt::mode(&copies.metadata().unwrap().permissions());
    assert_eq!(mode & 0o777, 0o700);
    // The cookie itself is nowhere on the disk.
    let secret = one.cookie.split(['=', '.']).nth(1).unwrap();
    for entry in fs::read_dir(copies).unwrap() {
        let name = entry.unwrap().file_name().into_string().unwrap();
        assert!(!name.contains(secret));
    }
}

/// What a search engine, a page of somebody else and a browser hear.
#[test]
fn the_demo_is_only_for_people_and_only_the_demo() {
    let (address, folder) = start("site-rules", Limits::default(), Space::default());
    let get = |what: &str| ask(&address, "203.0.113.7", &format!("GET {what}"), &[], b"");
    let page = get("/demo/");
    let life = "Path=/; Secure; HttpOnly; SameSite=Lax; Max-Age=3600";
    let cookie = &page.headers["set-cookie"];
    let (value, rules) = cookie.split_once("; ").unwrap();
    assert_eq!(rules, life);
    assert!(value.starts_with("__Host-lagune-demo="));
    assert_eq!(page.headers["x-robots-tag"], "noindex");
    assert_eq!(page.headers["cache-control"], "no-store");
    // The website shows it in a frame, and may know which address of it was open last.
    assert_eq!(page.headers["referrer-policy"], "same-origin");
    let policy = |answer: &Answer| answer.headers["content-security-policy"].clone();
    assert!(policy(&page).ends_with("frame-ancestors 'self'"));
    assert!(!page.headers.contains_key("x-frame-options"));

    let website = get("/");
    assert_eq!((website.status, get("/demo").status), (200, 307));
    assert_eq!(website.headers["referrer-policy"], "no-referrer");
    assert!(!website.headers.contains_key("set-cookie"));
    assert!(!website.headers.contains_key("x-robots-tag"));
    assert!(policy(&website).contains("frame-ancestors 'none'"));
    assert!(policy(&website).contains("frame-src 'self'"));
    // Otherwise the two could not open each other in the same tab with a transition.
    for header in ["cross-origin-opener-policy", "strict-transport-security"] {
        assert_eq!(website.headers[header], page.headers[header]);
    }
    let robots = String::from_utf8(get("/robots.txt").body).unwrap();
    assert!(!robots.contains("Disallow: /"), "{robots}");
    // It names the list of the pages, and each of them can be found.
    let home = "https://lagune.lucakammerer.de";
    let line = format!("\nSitemap: {home}/sitemap.xml\n");
    assert!(robots.contains(&line), "{robots}");
    let list = String::from_utf8(get("/sitemap.xml").body).unwrap();
    let places = list.split("<loc>").skip(1);
    let places = places.filter_map(|it| it.split_once("</loc>"));
    let places: Vec<_> = places.map(|(place, _)| place).collect();
    let pages = ["/", "/en", "/datenschutz"];
    assert_eq!(places, pages.map(|it| format!("{home}{it}")));
    for place in places {
        let answer = get(place.strip_prefix(home).unwrap());
        assert_eq!(answer.status, 200, "{place}");
        assert!(!answer.headers.contains_key("x-robots-tag"), "{place}");
    }

    // Nobody can sign in here, and there are no devices.
    let visitor = Visitor::new(&address, "203.0.113.7");
    let of_accounts = [
        "login",
        "logout",
        "devices",
        "browsers",
        "browsers/out",
        "devices/out",
        "password",
    ];
    for path in of_accounts {
        for base in ["/demo/web", "/web"] {
            for method in ["GET", "POST"] {
                let answer = visitor.ask(&format!("{method} {base}/{path}"), &[], b"{}");
                assert_eq!(answer.status, 404, "{method} {base}/{path}");
            }
        }
    }
    for path in [
        "login",
        "sync",
        "put",
        "get",
        "revoke",
        "sign-out",
        "signed-in",
        "restore",
        "devices",
    ] {
        let answer = visitor.ask(&format!("POST /{path}"), &[], b"");
        assert_eq!(answer.status, 404, "{path}");
    }
    // Somebody has mistyped it.
    for path in [
        "/nothing",
        "/demo/nothing",
        "/en/nothing",
        "/demo/web/nothing",
    ] {
        let headers = [("sec-fetch-site", "none")];
        let answer = ask(
            &address,
            "203.0.113.7",
            &format!("GET {path}"),
            &headers,
            b"",
        );
        assert_eq!(answer.status, 404, "{path}");
    }

    // A page of somebody else cannot do anything in the name of its visitor.
    let body = at(1, "folder").to_string();
    for from in [None, Some("none"), Some("same-site"), Some("cross-site")] {
        let mut headers = vec![
            DEMO,
            ("cookie", &*visitor.cookie),
            ("content-type", "application/json"),
        ];
        headers.extend(from.map(|from| ("sec-fetch-site", from)));
        for what in ["POST /demo/web/create", "GET /demo/web/deleted"] {
            let answer = ask(&address, "203.0.113.7", what, &headers, body.as_bytes());
            assert_eq!(answer.status, 403, "{what} {from:?}");
        }
    }
    // Nor can a form, and without the name of the account it may be a window of something else.
    let headers = [APP, ("cookie", &*visitor.cookie)];
    let what = "POST /demo/web/create";
    let answer = ask(&address, "203.0.113.7", what, &headers, body.as_bytes());
    assert_eq!(answer.outcome(), refused(401, "other_account"));
    assert_eq!(copies(&folder), [] as [&str; 0]);
    let answer = visitor.ask(what, &[("content-type", "text/plain")], body.as_bytes());
    assert_eq!(answer.status, 415);
}

/// Without a page before that gave it to them, a cookie is worth nothing and costs nothing.
#[test]
fn a_made_up_cookie_is_none() {
    let (address, folder) = start("site-cookies", Limits::default(), Space::default());
    let visitor = Visitor::new(&address, "203.0.113.7");
    let (name, value) = visitor.cookie.split_once('=').unwrap();
    let (secret, begin) = value.split_once('.').unwrap();
    let begin: i64 = begin.parse().unwrap();
    let mut wrong: Vec<String> = [begin + 100, begin - 3600, 0, -1, i64::MAX, i64::MIN]
        .map(|begin| format!("{secret}.{begin}"))
        .into();
    for text in [
        "",
        ".",
        "x.1",
        "../../etc.1",
        secret,
        "%00",
        &"7".repeat(5000),
    ] {
        wrong.push(text.into());
    }
    wrong.push(format!("{}.{begin}", &secret[1..]));
    wrong.push(format!("{secret}.{begin}.1"));
    for value in wrong {
        let cookie = format!("{name}={value}");
        let headers = [
            APP,
            DEMO,
            ("cookie", &*cookie),
            ("content-type", "application/json"),
        ];
        let body = at(1, "folder").to_string();
        for what in ["GET /demo/web/deleted", "POST /demo/web/create"] {
            let answer = ask(&address, &visitor.from, what, &headers, body.as_bytes());
            assert_eq!(answer.outcome(), refused(401, "demo_over"), "{cookie}");
        }
        // The page gives a new one.
        let answer = ask(&address, &visitor.from, "GET /demo/", &headers, b"");
        assert!(answer.status == 200 && answer.headers.contains_key("set-cookie"));
    }
    assert_eq!(copies(&folder), [] as [&str; 0]);
    assert_eq!(visitor.folder(1), done());
    // Whoever comes back within the hour goes on.
    let headers = [("cookie", &*visitor.cookie)];
    let answer = ask(&address, &visitor.from, "GET /demo/", &headers, b"");
    assert!(!answer.headers.contains_key("set-cookie"));
    assert!(String::from_utf8(answer.body).unwrap().contains("folder 1"));
}

#[test]
fn a_visitor_has_only_so_much_space() {
    let limits = Limits {
        bytes: 2_000_000,
        ..Limits::default()
    };
    let (address, folder) = start("site-bytes", limits, Space::default());
    let visitor = Visitor::new(&address, "203.0.113.7");
    let full = refused(507, "demo_full");
    assert_eq!(visitor.upload(1, "large", &[1; 2_000_001]), full);
    assert_eq!(visitor.upload(2, "half", &[2; 1_000_000]), done());
    // Many at once get no more than one after the other.
    let results = thread::scope(|scope| {
        let threads: Vec<_> = (10..18)
            .map(|id| {
                let visitor = &visitor;
                scope.spawn(move || {
                    let bytes = vec![u8::try_from(id).unwrap(); 600_000];
                    visitor.upload(id, &id.to_string(), &bytes)
                })
            })
            .collect();
        let results = threads.into_iter().map(|it| it.join().unwrap());
        results.collect::<Vec<_>>()
    });
    let stored = results.iter().filter(|it| **it == done()).count();
    assert_eq!(stored, 1, "{results:?}");
    assert!(results.iter().all(|it| *it == done() || *it == full));
    // A small one needs a block and an entry in the journal, so many of them are not for nothing either.
    let small = (100..200).take_while(|id| {
        let name = id.to_string();
        visitor.upload(*id, &name, name.as_bytes()) == done()
    });
    let small = small.count();
    assert!((1..95).contains(&small), "{small}");
    // What was uploaded is there, and others have what they had.
    let names = visitor.names();
    assert!(names.contains("half") && !names.contains("large"));
    assert_eq!(Visitor::new(&address, "203.0.113.8").folder(1), done());
    assert_eq!(copies(&folder).len(), 2);
}

#[test]
fn a_visitor_has_only_so_many_changes() {
    let limits = Limits {
        changes: 5,
        ..Limits::default()
    };
    let (address, _) = start("site-changes", limits, Space::default());
    let visitor = Visitor::new(&address, "203.0.113.7");
    let full = refused(507, "demo_full");
    for id in 1..=4 {
        assert_eq!(visitor.folder(id), done());
    }
    assert_eq!(visitor.upload(5, "file", b"bytes"), done());
    assert_eq!(visitor.folder(6), full);
    assert_eq!(visitor.upload(7, "another", b"bytes"), full);
    let root = visitor.json(&format!("folder/{ROOT}"));
    let id = &root["entries"][0]["id"];
    let delete = json!({ "id": id, "seen": root["seen"] });
    assert_eq!(visitor.post("delete", &delete), full);
    // Another try with the same does nothing, so it is none.
    assert_eq!(visitor.folder(1), done());
    assert_eq!(visitor.json(&format!("folder/{ROOT}")), root);
}

/// Whoever has deleted something by mistake has often no change left.
#[test]
fn a_visitor_can_always_bring_back_what_they_deleted() {
    let limits = Limits {
        changes: 6,
        all_changes: 9,
        percent_of_one: 100,
        ..Limits::default()
    };
    let (address, _) = start("site-undelete", limits, Space::default());
    let visitor = Visitor::new(&address, "203.0.113.7");
    let names = visitor.names();
    assert_eq!(visitor.folder(1), done());
    for id in [2, 3] {
        let mut place = at(id, &format!("inside {id}"));
        place["parent"] = format!("{:032x}", 1).into();
        assert_eq!(visitor.post("create", &place), done());
    }
    let ask = |path: &str, body: &Value| {
        let headers = [("content-type", "application/json")];
        let what = format!("POST /demo/web/{path}");
        let answer = visitor.ask(&what, &headers, body.to_string().as_bytes());
        assert_eq!(answer.status, 200);
        answer.json()
    };
    let seen = visitor.json(&format!("folder/{ROOT}"))["seen"].clone();
    let deleted = ask(
        "delete",
        &json!({ "id": format!("{:032x}", 1), "seen": seen }),
    );
    assert_eq!(visitor.names(), names);
    let full = refused(507, "demo_full");
    assert_eq!(visitor.folder(4), full);
    // The second time changes nothing.
    for _ in 0..2 {
        let back = ask("undelete", &json!({ "deletion": deleted["deletion"] }));
        let inside = visitor.json(&format!("folder/{}", back["id"].as_str().unwrap()));
        assert_eq!(inside["entries"].as_array().unwrap().len(), 2);
    }
    assert_eq!(visitor.folder(4), full);
}

#[test]
fn all_visitors_together_have_only_so_much() {
    let limits = Limits {
        copies: 3,
        copies_of_one: 2,
        ..Limits::default()
    };
    let (address, folder) = start("site-copies", limits, Space::default());
    let one = "203.0.113.7";
    let [first, second, third] = [(); 3].map(|()| Visitor::new(&address, one));
    let from_elsewhere = Visitor::new(&address, "203.0.113.8");
    let last = Visitor::new(&address, "203.0.113.9");
    assert_eq!(first.folder(1), done());
    assert_eq!(second.folder(1), done());
    assert_eq!(third.folder(1), refused(429, ""));
    // What is before the last address can be made up.
    let made_up = Visitor {
        from: format!("198.51.100.1, {one}"),
        ..Visitor::new(&address, one)
    };
    assert_eq!(made_up.folder(1), refused(429, ""));
    // They can still look at it.
    assert_eq!(third.get("folders").status, 200);
    assert_eq!(from_elsewhere.folder(1), done());
    assert_eq!(last.folder(1), refused(503, "demo_busy"));
    assert_eq!(copies(&folder).len(), 3);
    // To look at it, nobody needs a copy, and whoever has one goes on.
    let newcomer = Visitor::new(&address, "203.0.113.10");
    assert_eq!(newcomer.names(), last.names());
    assert_eq!(newcomer.folder(1), refused(503, "demo_busy"));
    assert_eq!(first.folder(2), done());

    // The same for what they upload.
    let limits = Limits {
        all_bytes: 4_300_000,
        percent_of_one: 100,
        ..Limits::default()
    };
    let (address, _) = start("site-all-bytes", limits, Space::default());
    let from = |last: u8| Visitor::new(&address, &format!("203.0.113.{last}"));
    let [first, second, third] = [7, 8, 9].map(from);
    let busy = refused(503, "demo_busy");
    assert_eq!(first.upload(1, "a", &[1; 800_000]), done());
    assert_eq!(second.upload(1, "b", &[2; 800_000]), busy);
    assert_eq!(second.upload(2, "c", &[2; 8_000]), done());
    assert_eq!(third.folder(1), busy);

    // And for how much they change, because all of that is in memory.
    let limits = Limits {
        all_changes: 5,
        percent_of_one: 100,
        ..Limits::default()
    };
    let (address, _) = start("site-all-changes", limits, Space::default());
    let from = |last: u8| Visitor::new(&address, &format!("203.0.113.{last}"));
    let [first, second] = [7, 8].map(from);
    for id in 1..=3 {
        assert_eq!(first.folder(id), done());
    }
    assert_eq!([second.folder(1), second.folder(2)], [done(), done()]);
    assert_eq!(second.folder(3), busy);
    assert_eq!(first.folder(4), busy);
}

/// Whoever has used up the part of their address hears that it is about them.
#[test]
fn an_address_has_only_a_part_of_everything() {
    let limits = Limits {
        all_bytes: 30_000_000,
        all_changes: 40,
        ..Limits::default()
    };
    let (address, folder) = start("site-part", limits, Space::default());
    let [one, other] = [7, 8].map(|it| Visitor::new(&address, &format!("203.0.113.{it}")));
    let often = refused(429, "");
    assert_eq!(one.upload(1, "a", &[1; 800_000]), done());
    assert_eq!(one.upload(2, "b", &[2; 800_000]), often);
    for id in 3..=5 {
        assert_eq!(one.folder(id), done());
    }
    assert_eq!(one.folder(6), often);
    assert_eq!(other.upload(1, "a", &[1; 800_000]), done());
    assert_eq!(other.folder(3), done());
    // Each copy has hundreds of folders, and the disk of the tests is a small one.
    fs::remove_dir_all(folder).unwrap();
}

/// One line has thousands of networks in version 6, and each of them looks like an address.
#[test]
fn the_networks_of_one_line_have_a_limit_together() {
    let limits = Limits {
        copies_of_one: 2,
        requests_of_one: 10,
        ..Limits::default()
    };
    let (address, _) = start("site-networks", limits, Space::default());
    let from = |site: usize, network: usize| format!("2001:db8:{site}:{network}::1");
    let mut copied = 0;
    for network in 0..12 {
        let visitor = Visitor::new(&address, &from(1, network));
        match visitor.folder(1) {
            (200, _) => copied += 1,
            other => assert_eq!(other, refused(429, "")),
        }
    }
    assert_eq!(copied, 8);
    assert_eq!(Visitor::new(&address, &from(2, 0)).folder(1), done());
    let status = |from: &str| ask(&address, from, "GET /demo/", &[], b"").status;
    let asked = (0..100).take_while(|network| status(&from(1, 100 + network)) == 200);
    assert_eq!(asked.count(), 40 - 24);
    assert_eq!(status(&from(2, 1)), 200);
    assert_eq!(status("203.0.113.7"), 200);
}

#[test]
fn an_address_may_ask_only_so_often() {
    let limits = Limits {
        requests_of_one: 5,
        ..Limits::default()
    };
    let (address, _) = start("site-requests", limits, Space::default());
    let ask_from = |from: &str| {
        let answer = ask(&address, from, "GET /demo/", &[], b"");
        (answer.status, answer.headers.get("retry-after").cloned())
    };
    for number in 0..5 {
        let from = format!("198.51.100.{number}, 203.0.113.7");
        assert_eq!(ask_from(&from).0, 200);
    }
    let later = (429, Some("600".into()));
    assert_eq!(ask_from("203.0.113.7"), later);
    assert_eq!(ask_from("198.51.100.99, 203.0.113.7"), later);
    assert_eq!(ask_from("203.0.113.8").0, 200);
    // The website and the files of the app are the same for all, so they cost next to nothing.
    for what in ["GET /", "GET /demo/app/app.js"] {
        assert_eq!(ask(&address, "203.0.113.7", what, &[], b"").status, 200);
    }
}

/// Otherwise everybody would be locked out in the end.
#[test]
fn whoever_waits_may_ask_again() {
    let limits = Limits {
        requests_of_one: 5,
        window: Duration::from_secs(3),
        ..Limits::default()
    };
    let (address, _) = start("site-window", limits, Space::default());
    let status = || ask(&address, "203.0.113.7", "GET /demo/", &[], b"").status;
    for _ in 0..2 {
        wait_until("it asked too often once", || status() == 200);
        wait_until("there is no limit", || status() == 429);
    }
}

/// The program itself, with what only its variables say.
#[test]
fn the_program_does_what_its_variables_say() {
    let folder = empty_folder("site-variables");
    let mut command = site(&folder);
    command.env("LAGUNE_ADDRESS_HEADER", "CF-Connecting-IP");
    let process = Process::spawn(command);
    let copy = |number: usize, visitor: &str| {
        let from = format!("198.51.100.{number}");
        let headers = [
            ("content-type", "application/json"),
            ("cf-connecting-ip", visitor),
        ];
        let body = at(1, "folder").to_string();
        let visit = Visitor::new(&process.address, &from);
        let answer = visit.ask("POST /demo/web/create", &headers, body.as_bytes());
        answer.outcome()
    };
    for number in 0..10 {
        assert_eq!(copy(number, "203.0.113.7"), done());
    }
    assert_eq!(copy(10, "203.0.113.7"), refused(429, ""));
    assert_eq!(copy(1, "203.0.113.8"), done());
    drop(process);

    let mut command = site(&folder);
    command.env(common::KEEP_FREE, "1000000000000");
    let process = Process::spawn(command);
    let visitor = Visitor::new(&process.address, "203.0.113.7");
    assert!(!visitor.names().is_empty());
    assert_eq!(visitor.folder(1), refused(507, "full"));
}

/// Only the head of an upload, so that the test decides when the bytes come.
fn start_upload(visitor: &Visitor, id: u128, len: usize) -> TcpStream {
    let mut stream = TcpStream::connect(visitor.address).unwrap();
    let head = format!(
        "POST /demo/web/upload HTTP/1.1\r\nHost: lagune.example\r\nX-Forwarded-Proto: https\r\n\
         X-Forwarded-For: {}\r\nSec-Fetch-Site: same-origin\r\nCookie: {}\r\nLagune-Account: demo\r\n\
         Lagune-File: {}\r\nConnection: close\r\nContent-Length: {len}\r\n\r\n",
        visitor.from,
        visitor.cookie,
        at(id, &format!("slow {id}"))
    );
    stream.write_all(head.as_bytes()).unwrap();
    stream.set_read_timeout(Some(LONG * 3)).unwrap();
    stream
}

fn status(stream: &mut TcpStream) -> String {
    let mut start = [0; 12];
    let answer = stream.read_exact(&mut start);
    answer.expect("the server waits for more");
    String::from_utf8(start.into()).unwrap()
}

/// Everything of a visitor is gone after their hour, whatever is under way.
#[test]
fn after_the_visit_nothing_is_left() {
    let limits = Limits {
        life: 4,
        ..Limits::default()
    };
    let (address, folder) = start("site-over", limits, Space::default());
    let visitor = Visitor::new(&address, "203.0.113.7");
    assert_eq!(visitor.upload(1, "file", b"secret"), done());
    assert_eq!(copies(&folder).len(), 1);
    let mut upload = start_upload(&visitor, 2, 1000);
    upload.write_all(&[7; 500]).unwrap();

    let over = refused(401, "demo_over");
    let file = format!("file/{:032x}", 1);
    // Not the file, which would break off if the end came while it is sent.
    wait_until("it goes on", || visitor.get("folders").outcome() == over);
    assert_eq!(visitor.get(&file).outcome(), over);
    assert!(now() >= visitor.start["until"].as_i64().unwrap());
    wait_until("the copy stays", || copies(&folder).is_empty());
    upload.write_all(&[7; 500]).unwrap();
    assert_eq!(status(&mut upload), "HTTP/1.1 401");
    assert_eq!(visitor.folder(3), over);
    assert_eq!(copies(&folder), [] as [&str; 0]);

    // The page begins a new visit, also for this browser.
    let headers = [("cookie", &*visitor.cookie)];
    let answer = ask(&address, &visitor.from, "GET /demo/", &headers, b"");
    assert!(answer.headers.contains_key("set-cookie"));
    assert!(!String::from_utf8(answer.body).unwrap().contains("\"file\""));
}

/// Changes at the very moment when the copy goes. Whatever they hear, nothing may stay.
#[test]
fn whoever_changes_something_at_the_end_leaves_nothing() {
    let limits = Limits {
        life: 3,
        requests_of_one: u32::MAX,
        percent_of_one: 100,
        ..Limits::default()
    };
    let (address, folder) = start("site-end", limits, Space::default());
    thread::scope(|scope| {
        for _ in 0..8 {
            scope.spawn(|| {
                let visitor = Visitor::new(&address, "203.0.113.7");
                let end = Instant::now() + Duration::from_secs(5);
                for id in 1.. {
                    let answer = match id % 2 {
                        0 => visitor.folder(id),
                        _ => visitor.upload(id, &id.to_string(), &id.to_le_bytes()),
                    };
                    assert!(
                        answer == done() || answer == refused(401, "demo_over"),
                        "{answer:?}"
                    );
                    if Instant::now() > end {
                        assert_ne!(answer, done());
                        break;
                    }
                }
            });
        }
    });
    wait_until("a copy stays", || copies(&folder).is_empty());
    let visitor = Visitor::new(&address, "203.0.113.7");
    assert_eq!(visitor.folder(1), done());
}

/// Nobody can keep a place with a byte now and then.
#[test]
fn slow_uploads_keep_nobody_waiting_for_ever() {
    let limits = Limits {
        patience: Duration::from_secs(4),
        ..Limits::default()
    };
    let (address, _) = start("site-slow", limits, Space::default());
    let slow = Visitor::new(&address, "203.0.113.7");
    let start_one = |id| {
        let mut stream = start_upload(&slow, id, 1000);
        let mut same = stream.try_clone().unwrap();
        // Not one of them is ever silent for long.
        thread::spawn(move || {
            while same.write_all(b"7").is_ok() {
                thread::sleep(Duration::from_millis(200));
            }
        });
        stream.flush().unwrap();
        stream
    };
    let mut uploads: Vec<_> = (1..=30).map(start_one).collect();
    thread::sleep(Duration::from_millis(300));
    // Others are not in line behind them.
    let other = Visitor::new(&address, "203.0.113.8");
    let start = Instant::now();
    assert_eq!(other.upload(1, "file", b"bytes"), done());
    assert!(start.elapsed() < Duration::from_secs(3));
    // Only some have a place, and the others do not wait for it for ever.
    let answers = uploads.iter_mut().map(|stream| {
        let mut start = [0; 12];
        // Who still sends something when the server hangs up may not see why.
        let _ = stream.read_exact(&mut start);
        String::from_utf8_lossy(&start).into_owned()
    });
    let answers: Vec<_> = answers.collect();
    let busy = answers.iter().filter(|it| *it == "HTTP/1.1 503").count();
    assert!(busy >= 1, "{answers:?}");
    assert!(answers.iter().all(|it| it != "HTTP/1.1 200"));
    assert!(start.elapsed() < Duration::from_secs(20));
}

/// What a failed upload has stored goes at once, and so does the space that it has announced.
#[test]
fn an_upload_that_fails_leaves_its_space_to_others() {
    const FREE: u64 = 12_000_000;
    // Some goes while this looks.
    fn size(folder: &Path) -> u64 {
        let entries = fs::read_dir(folder).into_iter().flatten().flatten();
        let sizes = entries.map(|entry| match entry.metadata() {
            Ok(it) if it.is_dir() => size(&entry.path()),
            Ok(it) => it.len(),
            Err(_) => 0,
        });
        sizes.sum()
    }
    // Only what comes from now on counts, and there is no folder yet.
    let copies = Arc::new(Mutex::new((PathBuf::new(), 0)));
    let same = copies.clone();
    let taken = move || {
        let (folder, before) = &*same.lock().unwrap();
        size(folder).saturating_sub(*before)
    };
    let disk = taken.clone();
    let space = Space::measured(1, move || Ok(FREE.saturating_sub(disk())));
    let (address, folder) = start("site-failed", Limits::default(), space);
    let visitors = [7, 8].map(|it| Visitor::new(&address, &format!("203.0.113.{it}")));
    for visitor in &visitors {
        assert_eq!(visitor.folder(1), done());
    }
    let folder = folder.join("demo-copies");
    *copies.lock().unwrap() = (folder.clone(), size(&folder));
    let [first, second] = &visitors;
    let full = refused(507, "full");
    // More than half of what is free, so that there is only space for one of them.
    let bytes = random_bytes("large", 8_000_000);
    let mut broken = start_upload(first, 2, bytes.len());
    broken.write_all(&bytes[1..]).unwrap();
    wait_until("nothing is stored", || taken() > 1_000_000);
    assert_eq!(second.upload(3, "too much", &bytes), full);
    assert_eq!(second.upload(4, "small", b"small"), done());
    drop(broken);
    wait_until("its chunks stay", || taken() < 1_000_000);
    assert_eq!(second.upload(3, "too much", &bytes), done());
    assert!(second.get(&format!("file/{:032x}", 3)).body == bytes);
}

/// Whoever leaves in the middle keeps no space from the others.
#[test]
fn a_visitor_sends_a_file_in_parts() {
    const FREE: u64 = 17_000_000;
    let space = Space::measured(1, || Ok(FREE));
    let (address, _) = start("site-parts", Limits::default(), space);
    let [one, other] = [7, 8].map(|it| Visitor::new(&address, &format!("203.0.113.{it}")));
    let send = |start: usize, size: usize, bytes: &[u8]| {
        let place = at(1, "in parts").to_string();
        let part = json!({ "upload": "1", "start": start, "size": size }).to_string();
        let headers = [("lagune-file", &*place), ("lagune-part", &*part)];
        one.ask("POST /demo/web/part", &headers, bytes)
    };
    let bytes = random_bytes("in parts", 16_000_000);
    let much = send(0, 50_000_000, &bytes[..5_000_000]);
    assert_eq!(much.outcome(), refused(507, "demo_full"));
    let answer = send(0, bytes.len(), &bytes[..5_000_000]).json();
    let next = usize::try_from(answer["arrived"].as_u64().unwrap()).unwrap();
    assert!(next > 0);
    assert_eq!(other.upload(2, "whole", &bytes[..12_000_000]), done());
    let answer = send(next, bytes.len(), &bytes[next..]).json();
    assert_eq!(answer, json!({ "arrived": bytes.len() }));
    assert!(one.get(&format!("file/{:032x}", 1)).body == bytes);
}

/// Each of them needs a little memory, also if it only waits.
#[test]
fn an_address_has_only_so_many_requests_at_once() {
    let (address, _) = start("site-at-once", Limits::default(), Space::default());
    let slow = Visitor::new(&address, "203.0.113.7");
    let mut uploads: Vec<_> = (1..=80)
        .map(|id| start_upload(&slow, id, 1_000_000))
        .collect();
    // The last ones are refused at once, and the others go on.
    let refused_at = |stream: &mut TcpStream| {
        let mut start = [0; 12];
        stream
            .set_read_timeout(Some(Duration::from_millis(50)))
            .unwrap();
        stream.read_exact(&mut start).is_ok() && start == *b"HTTP/1.1 429"
    };
    let mut refused = 0;
    wait_until("too many wait", || {
        uploads.retain_mut(|stream| !refused_at(stream));
        refused = 80 - uploads.len();
        refused >= 16
    });
    assert_eq!(refused, 16);
    assert_eq!(slow.get("folders").status, 429);
    let other = Visitor::new(&address, "203.0.113.8");
    assert_eq!(other.upload(1, "file", b"bytes"), done());
    drop(uploads);
    wait_until("they still count", || slow.get("folders").status == 200);

    // Nobody needs such a long head.
    let long = "x".repeat(100_000);
    let mut stream = TcpStream::connect(&address).unwrap();
    let head = format!(
        "GET / HTTP/1.1\r\nHost: lagune.example\r\nConnection: close\r\nX-Long: {long}\r\n\r\n"
    );
    // It may hang up before it has all of it.
    let _ = stream.write_all(head.as_bytes());
    let mut answer = Vec::new();
    let _ = stream.read_to_end(&mut answer);
    assert!(!answer.starts_with(b"HTTP/1.1 200"));
}

/// Somebody opens many connections and never says what they want.
#[test]
fn whoever_asks_nothing_is_not_waited_for() {
    let limits = Limits {
        head: Duration::from_secs(2),
        ..Limits::default()
    };
    let (address, _) = start("site-heads", limits, Space::default());
    let begin = Instant::now();
    let mut open: Vec<_> = ["", "GET /demo/ HTTP/1.1\r\nHost: lagune.example\r\nX-Half"]
        .map(|head| {
            let mut stream = TcpStream::connect(&address).unwrap();
            stream.write_all(head.as_bytes()).unwrap();
            stream.set_read_timeout(Some(LONG)).unwrap();
            stream
        })
        .into();
    for stream in &mut open {
        // It may say why, or just hang up.
        let _ = stream.read_to_end(&mut Vec::new());
    }
    assert!(begin.elapsed() >= Duration::from_secs(1));
    assert!(begin.elapsed() < LONG);
}

/// Whoever stops to read would keep all places for downloads, for as long as they like.
#[test]
fn a_download_that_nobody_reads_ends() {
    let limits = Limits {
        patience: Duration::from_secs(3),
        ..Limits::default()
    };
    let (address, _) = start("site-stalled", limits, Space::default());
    let from = |number: usize| format!("203.0.113.{number}");
    // Much more than the system keeps for a connection.
    let bytes = vec![7; 15_000_000];
    let visitors: Vec<_> = (0..3)
        .map(|number| Visitor::new(&address, &from(number)))
        .collect();
    let mut open = Vec::new();
    for visitor in &visitors {
        assert_eq!(visitor.upload(1, "large", &bytes), done());
        for _ in 0..8 {
            let mut stream = TcpStream::connect(&address).unwrap();
            let head = format!(
                "GET /demo/web/file/{:032x} HTTP/1.1\r\nHost: lagune.example\r\n\
                 X-Forwarded-For: {}\r\nSec-Fetch-Site: same-origin\r\nCookie: {}\r\n\r\n",
                1, visitor.from, visitor.cookie
            );
            stream.write_all(head.as_bytes()).unwrap();
            open.push(stream);
        }
    }
    // There is a place at once, because no visitor can have all of them.
    let start = Instant::now();
    let other = Visitor::new(&address, "203.0.113.99");
    let sample = other.json("recent")["files"][0]["id"].clone();
    let sample = other.get(&format!("file/{}", sample.as_str().unwrap()));
    assert_eq!(sample.status, 200);
    assert!(start.elapsed() < Duration::from_secs(2));
    // Whoever goes on reading gets all of it, when their own others have ended.
    let whole = || visitors[0].get(&format!("file/{:032x}", 1)).body == bytes;
    wait_until("the others do not end", whole);
}

/// The disk is that of the accounts too, or of whatever else the computer does.
#[test]
fn an_almost_full_disk_gets_no_copies() {
    const KEEP: u64 = 1_000_000;
    let free = Arc::new(AtomicU64::new(KEEP + 10_000_000));
    let same = free.clone();
    let space = Space::measured(KEEP, move || Ok(same.load(Ordering::Relaxed)));
    let (address, folder) = start("site-disk", Limits::default(), space);
    let visitor = Visitor::new(&address, "203.0.113.7");
    assert_eq!(visitor.upload(1, "file", b"bytes"), done());

    free.store(KEEP + 1_000_000, Ordering::Relaxed);
    let full = refused(507, "full");
    assert_eq!(visitor.upload(2, "large", &[1; 2_000_000]), full);
    assert_eq!(visitor.upload(3, "small", b"other bytes"), done());
    let other = Visitor::new(&address, "203.0.113.7");
    assert_eq!(other.folder(1), full);
    assert_eq!(copies(&folder).len(), 1);
    free.store(KEEP + 10_000_000, Ordering::Relaxed);
    assert_eq!(other.folder(1), done());
}

/// Also after `kill -9`. Only what this program has made may go.
#[test]
fn a_restart_ends_all_visits() {
    let folder = empty_folder("site-restart");
    let process = Process::spawn(site(&folder));
    let visitor = Visitor::new(&process.address, "203.0.113.7");
    assert_eq!(visitor.upload(1, "file", b"secret"), done());
    let Visitor { cookie, .. } = visitor;
    // Two servers would delete the copies of each other.
    let second = site(&folder).output().unwrap();
    assert_eq!(second.status.code(), Some(1));
    drop(process);

    let copies_folder = folder.join("demo-copies");
    let others = ["thesis", "copy-of my thesis", "gone-fishing", "view-"];
    for name in others {
        fs::create_dir(copies_folder.join(name)).unwrap();
        fs::write(copies_folder.join(name).join("file"), "mine").unwrap();
    }
    fs::write(folder.join("letter.txt"), "mine").unwrap();
    assert_eq!(copies(&folder).len(), 3);
    // The cookie only has the second.
    let (_, visited) = cookie.rsplit_once('.').unwrap();
    let visited = Duration::from_secs(visited.parse().unwrap());
    wait_until("the clock stands still", || {
        SystemTime::UNIX_EPOCH.elapsed().unwrap() >= visited + Duration::from_secs(1)
    });
    let process = Process::spawn(site(&folder));
    assert_eq!(copies(&folder).len(), 2);
    for name in others {
        assert!(copies_folder.join(name).join("file").exists(), "{name}");
    }
    assert!(folder.join("letter.txt").exists());
    let visitor = Visitor {
        cookie,
        ..Visitor::new(&process.address, "203.0.113.7")
    };
    assert_eq!(visitor.get("folders").outcome(), refused(401, "demo_over"));
}

/// Whoever can write into the folder of the data must not get other folders deleted.
#[test]
fn a_link_leads_nowhere() {
    let folder = empty_folder("site-link");
    let others = folder.join("others");
    fs::create_dir_all(others.join("copy-7")).unwrap();
    let data = folder.join("data");
    fs::create_dir(&data).unwrap();
    symlink(&others, data.join("demo-copies")).unwrap();
    let output = site(&data).output().unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(others.join("copy-7").exists());

    // One inside is only a name.
    fs::remove_file(data.join("demo-copies")).unwrap();
    fs::create_dir(data.join("demo-copies")).unwrap();
    symlink(&others, data.join("demo-copies/copy-8")).unwrap();
    drop(Process::spawn(site(&data)));
    assert!(others.join("copy-7").exists());
}

/// As many as there can be, on the computer that the demo has.
#[test]
fn two_hundred_copies_fit_into_the_memory() {
    let folder = empty_folder("site-memory");
    let process = Process::spawn(site(&folder));
    let mut slowest = Duration::ZERO;
    let start = Instant::now();
    let mut visitors = Vec::new();
    for number in 0..200 {
        let visitor = Visitor::new(&process.address, &format!("203.0.113.{number}"));
        let start = Instant::now();
        assert_eq!(visitor.folder(1), done());
        slowest = slowest.max(start.elapsed());
        visitors.push(visitor);
    }
    let whole = start.elapsed();
    for visitor in &visitors {
        assert!(visitor.names().contains("folder 1"));
    }
    let kilobytes = most_memory(&process);
    // Not with `println`, which is only shown if the test fails.
    writeln!(
        stdout(),
        "200 visits and copies in {whole:?}, the slowest copy in {slowest:?}, {} MB",
        kilobytes / 1024
    )
    .unwrap();
    assert!(kilobytes < 300 * 1024, "{kilobytes} kB");
    assert!(whole < Duration::from_secs(60), "{whole:?}");
    let last = Visitor::new(&process.address, "203.0.113.250");
    assert_eq!(last.folder(1), refused(503, "demo_busy"));

    // Some of them want to have all of it. The container has 512 MB.
    let (hostile, others) = visitors.split_at(36);
    let (listing, hostile) = hostile.split_at(12);
    let (loading, undoing) = hostile.split_at(12);
    let open: Vec<_> = thread::scope(|scope| {
        let undoing = undoing.iter().map(|visitor| {
            scope.spawn(move || {
                // Together with what the others do, almost all changes that there are.
                let back = bring_back_every_part(visitor, 85, &"a".repeat(200));
                assert_eq!(back, 85 * 86 / 2);
                Vec::new()
            })
        });
        let listing = listing.iter().map(|visitor| {
            scope.spawn(move || {
                // JSON makes six bytes of each, so this is almost as long as an answer can be.
                for id in 100..840 {
                    let name = format!("{id}{}", "\u{1}".repeat(200));
                    assert_eq!(visitor.post("create", &at(id, &name)), done());
                }
                assert!(visitor.get(&format!("folder/{ROOT}")).body.len() > 900_000);
                let what = format!("web/folder/{ROOT}");
                (0..40)
                    .map(|_| start_reading(visitor, &what))
                    .collect::<Vec<_>>()
            })
        });
        let loading = loading.iter().map(|visitor| {
            scope.spawn(move || {
                let bytes = random_bytes(&visitor.cookie, 15_000_000);
                assert_eq!(visitor.upload(2, "large", &bytes), done());
                let what = format!("web/file/{:032x}", 2);
                let mut open: Vec<_> = (0..10).map(|_| start_reading(visitor, &what)).collect();
                for id in 3..8 {
                    let mut stream = start_upload(visitor, id, bytes.len());
                    // It reads no more if there is no place.
                    stream
                        .set_write_timeout(Some(Duration::from_secs(2)))
                        .unwrap();
                    let _ = stream.write_all(&bytes[1..]);
                    open.push(stream);
                }
                open
            })
        });
        let threads: Vec<_> = undoing.chain(listing).chain(loading).collect();
        let open = threads.into_iter().flat_map(|it| it.join().unwrap());
        open.collect::<Vec<TcpStream>>()
    });
    // Everybody else goes on meanwhile.
    let start = Instant::now();
    let sample = last.json("recent")["files"][0]["id"].clone();
    let sample = last.get(&format!("file/{}", sample.as_str().unwrap()));
    assert_eq!(sample.status, 200);
    assert_eq!(others[0].upload(9, "mine", b"bytes"), done());
    let waited = start.elapsed();
    let kilobytes = most_memory(&process);
    writeln!(
        stdout(),
        "200 visits and {} connections of hostile ones: {} MB, others wait {waited:?}",
        open.len(),
        kilobytes / 1024
    )
    .unwrap();
    assert!(kilobytes < 400 * 1024, "{kilobytes} kB");
    assert!(waited < Duration::from_secs(5), "{waited:?}");
    // The disk of the tests is a small one.
    drop(process);
    fs::remove_dir_all(folder).unwrap();
}

/// Makes so many folders in each other, deletes them, and undoes that for each of them alone. How many came
/// back.
fn bring_back_every_part(visitor: &Visitor, folders: u128, name: &str) -> u128 {
    for id in 1..=folders {
        let mut place = at(1000 + id, name);
        if id > 1 {
            place["parent"] = format!("{:032x}", 999 + id).into();
        }
        assert_eq!(visitor.post("create", &place), done());
    }
    let seen = visitor.json(&format!("folder/{ROOT}"))["seen"].clone();
    let mut back = 0;
    for id in 1..=folders {
        let headers = [("content-type", "application/json")];
        let body = json!({ "id": format!("{:032x}", 1000 + id), "seen": seen }).to_string();
        let answer = visitor.ask("POST /demo/web/delete", &headers, body.as_bytes());
        if answer.status != 200 {
            continue;
        }
        let deletion = answer.json()["deletion"].clone();
        let undo = json!({ "deletion": deletion, "parent": ROOT, "name": format!("back {id}") });
        if visitor.post("undelete", &undo).0 == 200 {
            back += folders + 1 - id;
        }
    }
    back
}

/// Others for each `seed`.
fn random_bytes(seed: &str, len: usize) -> Vec<u8> {
    let mut bytes = vec![0; len];
    let mut hasher = blake3::Hasher::new();
    hasher.update(seed.as_bytes());
    hasher.finalize_xof().fill(&mut bytes);
    bytes
}

/// How much the server has ever needed, in kB.
fn most_memory(process: &Process) -> u64 {
    let status = fs::read_to_string(format!("/proc/{}/status", process.child.id())).unwrap();
    let line = status.lines().find(|line| line.starts_with("VmHWM:"));
    let number = line.unwrap().split_whitespace().nth(1).unwrap();
    number.parse().unwrap()
}

/// Asks for something in `/demo/` and never reads it.
fn start_reading(visitor: &Visitor, what: &str) -> TcpStream {
    let mut stream = TcpStream::connect(visitor.address).unwrap();
    let head = format!(
        "GET /demo/{what} HTTP/1.1\r\nHost: lagune.example\r\nX-Forwarded-For: {}\r\n\
         Sec-Fetch-Site: same-origin\r\nCookie: {}\r\n\r\n",
        visitor.from, visitor.cookie
    );
    stream.write_all(head.as_bytes()).unwrap();
    stream
}

/// Sites below the same domain belong to others. A cookie without `__Host-` can also come from one of
/// them, for all names of the domain and with a longer path, which browsers send first. Then what a visitor
/// uploads is in a copy that somebody else can read.
#[test]
fn no_other_site_can_set_the_cookie_of_a_visitor() {
    let (address, _) = start("site-neighbour", Limits::default(), Space::default());
    let attacker = Visitor::new(&address, "203.0.113.8");
    let victim = Visitor::new(&address, "203.0.113.7");
    let both = format!("{}; {}", attacker.cookie, victim.cookie);
    let place = at(1, "private").to_string();
    let headers = [APP, DEMO, ("cookie", &*both), ("lagune-file", &*place)];
    let what = "POST /demo/web/upload";
    ask(&address, &victim.from, what, &headers, b"private");
    let read = attacker.get(&format!("file/{:032x}", 1));
    assert!(
        victim.cookie.starts_with("__Host-"),
        "{} lets a neighbour choose the copy, who then reads {:?}",
        victim.cookie.split('=').next().unwrap(),
        String::from_utf8_lossy(&read.body)
    );
    // Whoever sends two of them is no browser. Nobody can say which one is right, so it is none.
    let answer = |cookie: &str, id: u128| {
        let place = at(id, "private").to_string();
        let headers = [APP, DEMO, ("cookie", cookie), ("lagune-file", &*place)];
        ask(&address, &victim.from, what, &headers, b"private").outcome()
    };
    let over = refused(401, "demo_over");
    let other_order = format!("{}; {}", victim.cookie, attacker.cookie);
    assert_eq!(answer(&both, 2), over);
    assert_eq!(answer(&other_order, 3), over);
    assert!(!attacker.names().contains("private"));
    // What a neighbour can set has another name, and does not count beside ours or alone.
    let (_, value) = attacker.cookie.split_once('=').unwrap();
    for (id, name) in [(5, "__Secure-lagune-demo"), (6, "lagune-demo")] {
        let foreign = format!("{name}={value}");
        assert_eq!(answer(&foreign, 4), over);
        assert_eq!(answer(&format!("{foreign}; {}", victim.cookie), id), done());
        assert!(victim.names().contains("private") && !attacker.names().contains("private"));
        let seen = victim.json(&format!("folder/{ROOT}"))["seen"].clone();
        let delete = json!({ "id": format!("{id:032x}"), "seen": seen });
        assert_eq!(victim.post("delete", &delete), done());
    }
}

/// One visitor makes the longest list there can be, and asks for it many times without reading it.
#[test]
fn answers_that_nobody_reads_fit_into_the_memory() {
    let folder = empty_folder("site-long-lists");
    let process = Process::spawn(site(&folder));
    let visitor = Visitor::new(&process.address, "203.0.113.7");
    let within = |id: u128, parent: &str, name: String| json!({ "id": format!("{id:032x}"), "parent": parent, "name": name });
    // JSON makes six bytes of each.
    let long = "\u{1}".repeat(250);
    let mut parent = ROOT.to_string();
    for id in 1..=15 {
        assert_eq!(
            visitor.post("create", &within(id, &parent, long.clone())),
            done()
        );
        parent = format!("{id:032x}");
    }
    for id in 1000..1984 {
        let name = format!("{id}{}", "\u{1}".repeat(200));
        let place = within(id, &parent, name).to_string();
        let answer = visitor.ask("POST /demo/web/upload", &[("lagune-file", &place)], b"");
        assert_eq!(answer.outcome(), done());
    }
    let seen = visitor.json(&format!("folder/{ROOT}"))["seen"].clone();
    let delete = json!({ "id": format!("{:032x}", 1), "seen": seen });
    assert_eq!(visitor.post("delete", &delete), done());
    let len = visitor.get("deleted").body.len();

    let mut open = Vec::new();
    for _ in 0..40 {
        let mut stream = TcpStream::connect(&process.address).unwrap();
        let head = format!(
            "GET /demo/web/deleted HTTP/1.1\r\nHost: lagune.example\r\nX-Forwarded-For: {}\r\n\
             Sec-Fetch-Site: same-origin\r\nCookie: {}\r\n\r\n",
            visitor.from, visitor.cookie
        );
        stream.write_all(head.as_bytes()).unwrap();
        open.push(stream);
    }
    thread::sleep(Duration::from_secs(10));
    let status = fs::read_to_string(format!("/proc/{}/status", process.child.id())).unwrap();
    let line = status
        .lines()
        .find(|line| line.starts_with("VmHWM:"))
        .unwrap();
    let kilobytes: u64 = line.split_whitespace().nth(1).unwrap().parse().unwrap();
    assert!(
        kilobytes < 512 * 1024,
        "{} MB for {} connections of one visitor with {len} bytes each",
        kilobytes / 1024,
        open.len()
    );
}

/// As in `a_download_that_nobody_reads_ends`, but whoever has the places reads a little all the time.
#[test]
fn slow_downloads_of_three_addresses_leave_places_for_others() {
    let limits = Limits {
        patience: Duration::from_secs(5),
        ..Limits::default()
    };
    let (address, _) = start("site-drip", limits, Space::default());
    let bytes = vec![7; 19_000_000];
    let mut open = Vec::new();
    for number in 0..3 {
        let visitor = Visitor::new(&address, &format!("203.0.113.{number}"));
        assert_eq!(visitor.upload(1, "large", &bytes), done());
        for _ in 0..8 {
            let mut stream = TcpStream::connect(&address).unwrap();
            let head = format!(
                "GET /demo/web/file/{:032x} HTTP/1.1\r\nHost: lagune.example\r\n\
                 X-Forwarded-For: {}\r\nSec-Fetch-Site: same-origin\r\nCookie: {}\r\n\r\n",
                1, visitor.from, visitor.cookie
            );
            stream.write_all(head.as_bytes()).unwrap();
            let short = Duration::from_millis(10);
            stream.set_read_timeout(Some(short)).unwrap();
            open.push(stream);
        }
    }
    let (stop, stopped) = mpsc::channel::<()>();
    let slow = thread::spawn(move || {
        let mut buffer = vec![0; 100_000];
        while stopped.recv_timeout(Duration::from_secs(1)).is_err() {
            for stream in &mut open {
                let _ = stream.read(&mut buffer);
            }
        }
    });
    // Twice as long as an answer may take.
    thread::sleep(Duration::from_secs(10));
    let start = Instant::now();
    let other = Visitor::new(&address, "203.0.113.99");
    let sample = other.json("recent")["files"][0]["id"].clone();
    let sample = other.get(&format!("file/{}", sample.as_str().unwrap()));
    stop.send(()).unwrap();
    slow.join().unwrap();
    assert_eq!(sample.outcome(), done(), "after {:?}", start.elapsed());
}

/// The place of an answer ends when the system has all of it. What nobody reads is in the memory of the
/// system then, and that of a container counts it too. Each answer here fits there as a whole.
#[test]
fn answers_that_nobody_reads_fit_into_the_memory_of_the_system() {
    let folder = empty_folder("site-unread");
    let process = Process::spawn(site(&folder));
    // In pages, for all connections of the computer.
    let memory = || -> u64 {
        let all = fs::read_to_string("/proc/net/sockstat").unwrap();
        let line = all.lines().find(|line| line.starts_with("TCP:")).unwrap();
        let number = line.split_whitespace().last().unwrap();
        number.parse::<u64>().unwrap() * 4 / 1024
    };
    let visitor = Visitor::new(&process.address, "203.0.113.7");
    assert_eq!(visitor.upload(1, "file", &vec![7; 1_000_000]), done());
    assert_eq!(visitor.upload(2, "small", &vec![7; 300_000]), done());
    let before = memory();
    let file = format!("web/file/{:032x}", 2);
    let mut open = Vec::new();
    for _ in 0..1000 {
        open.push(start_reading(&visitor, &file));
        thread::sleep(Duration::from_millis(3));
    }
    let start = Instant::now();
    let mut seen = Vec::new();
    for _ in 0..10 {
        seen.push((start.elapsed().as_secs(), memory().saturating_sub(before)));
        thread::sleep(Duration::from_secs(8));
    }
    let answered = open
        .iter()
        .filter(|stream| {
            stream.set_nonblocking(true).unwrap();
            stream.peek(&mut [0; 12]).is_ok_and(|len| len == 12)
        })
        .count();
    let most = seen.iter().map(|(_, it)| *it).max().unwrap();
    println!("{answered} unread answers of one address, (seconds, MB) in the system: {seen:?}");
    let own = most_memory(&process) / 1024;
    assert!(
        most + own < 400,
        "{answered} answers of one address, {own} MB in the process, (seconds, MB) in the system: {seen:?}"
    );
}

/// Every folder in a deletion is a deletion too, and `delete` names it to whoever asks a second time. An undo
/// does not look at the limits, so one visitor can use up the changes of everybody.
#[test]
fn bringing_back_the_parts_of_a_deletion_ends() {
    const FOLDERS: u128 = 60;
    let limits = Limits {
        changes: 200,
        all_changes: 1000,
        percent_of_one: 100,
        ..Limits::default()
    };
    let (address, _) = start("site-undelete-parts", limits, Space::default());
    let visitor = Visitor::new(&address, "203.0.113.7");
    let other = Visitor::new(&address, "203.0.113.8");
    assert_eq!(other.folder(1), done());
    let entries = bring_back_every_part(&visitor, FOLDERS, "folder");
    println!("{entries} entries came back of {FOLDERS} folders");
    assert_eq!(
        other.folder(2),
        done(),
        "one visitor brought back {entries} entries of {FOLDERS} folders"
    );
}

/// An upload has its whole space as soon as it says how long it is, also if it only waits for its turn. So a
/// single address takes far more than all uploads together may need.
#[test]
fn uploads_that_send_nothing_leave_space_for_others() {
    const MB: u64 = 1024 * 1024;
    let space = Space::measured(1, || Ok(600 * MB));
    let (address, _) = start("site-claims", Limits::default(), space);
    let other = Visitor::new(&address, "203.0.113.8");
    assert_eq!(other.folder(1), done());
    let slow = Visitor::new(&address, "203.0.113.7");
    let sizes = [(19 * MB, 33), (4 * MB, 6), (MB, 6), (MB / 4, 6)];
    let mut id = 10;
    let mut open = Vec::new();
    for (size, count) in sizes {
        for _ in 0..count {
            id += 1;
            open.push(start_upload(&slow, id, usize::try_from(size).unwrap()));
        }
        thread::sleep(Duration::from_secs(1));
    }
    let bytes = vec![7; 500_000];
    assert_eq!(other.upload(2, "file", &bytes), done());
    drop(open);
}

/// The first one has the space for all of it, also as long as nearly nothing of it is there.
#[test]
fn of_two_uploads_that_do_not_fit_together_one_arrives() {
    const FREE: u64 = 12_000_000;
    let space = Space::measured(1, || Ok(FREE));
    let (address, folder) = start("site-two-uploads", Limits::default(), space);
    let visitors = [7, 8].map(|it| Visitor::new(&address, &format!("203.0.113.{it}")));
    for visitor in &visitors {
        assert_eq!(visitor.folder(1), done());
    }
    let [first, second] = &visitors;
    let bytes = vec![7; 8_000_000];
    let mut slow = start_upload(first, 2, bytes.len());
    thread::sleep(Duration::from_secs(1));
    assert_eq!(second.upload(3, "large", &bytes), refused(507, "full"));
    slow.write_all(&bytes).unwrap();
    assert_eq!(status(&mut slow), "HTTP/1.1 200");
    fs::remove_dir_all(folder).unwrap();
}

/// The changes of all visitors are in the memory of one process, so there is a limit for all. As for copies,
/// one line must not be able to have all of it.
#[test]
fn one_line_cannot_use_up_the_changes_of_everybody() {
    let limits = Limits {
        changes: 100,
        all_changes: 600,
        ..Limits::default()
    };
    let (address, folder) = start("site-one-line", limits, Space::default());
    let other = Visitor::new(&address, "203.0.113.8");
    assert_eq!(other.folder(1), done());
    // One line gets 40 of the 200 copies for all, and needs only some of them.
    let mut changes = 0;
    for network in 0..7 {
        let visitor = Visitor::new(&address, &format!("2001:db8:1:{network}::1"));
        changes += (1..=100)
            .take_while(|id| visitor.folder(*id) == done())
            .count();
    }
    assert_eq!(
        other.folder(2),
        done(),
        "one line has made {changes} changes"
    );
    assert_eq!(changes, 120);
    fs::remove_dir_all(folder).unwrap();
}

/// Whoever has used up the part of their address gets it back when the copies there end.
#[test]
fn the_part_of_an_address_comes_back_with_its_copies() {
    let limits = Limits {
        life: 5,
        all_changes: 100,
        ..Limits::default()
    };
    let (address, folder) = start("site-part-again", limits, Space::default());
    let one = "2001:db8:1:1::1";
    for _ in 0..3 {
        let visitors = [(); 3].map(|()| Visitor::new(&address, one));
        let changes = visitors
            .iter()
            .map(|visitor| (1..).take_while(|id| visitor.folder(*id) == done()).count());
        assert_eq!(changes.sum::<usize>(), 10);
        wait_until("a copy stays", || copies(&folder).is_empty());
    }
    fs::remove_dir_all(folder).unwrap();
}

/// Each of them looks at what is left before it writes, and the others must not have the same.
#[test]
fn undos_at_the_same_time_stay_in_the_part_of_their_address() {
    const VISITORS: usize = 10;
    const FOLDERS: u128 = 285;
    let limits = Limits {
        requests_of_one: u32::MAX,
        ..Limits::default()
    };
    let part = limits.all_changes * limits.percent_of_one / 100;
    let (address, folder) = start("site-undos-at-once", limits, Space::default());
    let barrier = std::sync::Barrier::new(VISITORS);
    let back = thread::scope(|scope| {
        let undo = || {
            let visitor = Visitor::new(&address, "203.0.113.7");
            assert_eq!(visitor.folder(1), done());
            for id in 2..=FOLDERS {
                let mut place = at(id, &id.to_string());
                place["parent"] = format!("{:032x}", 1).into();
                assert_eq!(visitor.post("create", &place), done());
            }
            let seen = visitor.json(&format!("folder/{ROOT}"))["seen"].clone();
            let body = json!({ "id": format!("{:032x}", 1), "seen": seen }).to_string();
            let headers = [("content-type", "application/json")];
            let answer = visitor.ask("POST /demo/web/delete", &headers, body.as_bytes());
            let undo = json!({ "deletion": answer.json()["deletion"] });
            barrier.wait();
            visitor.post("undelete", &undo).0 == 200
        };
        let threads = [(); VISITORS].map(|()| scope.spawn(undo));
        let back = threads.into_iter().filter_map(|it| it.join().ok());
        back.filter(|back| *back).count()
    });
    let folders = u64::try_from(FOLDERS).unwrap();
    let used = folders * u64::try_from(2 * VISITORS + back).unwrap();
    fs::remove_dir_all(folder).unwrap();
    assert!(used <= part, "{used} changes of {part}");
}
