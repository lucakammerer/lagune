//! Kills the real program at its writes and answers, while a device sends, while a browser
//! uploads and deletes, and while old versions go. `tests/kills.rs` does the same without the network.
//!
//! What this does not find: a chunk that was only written by half is in `tests/kills.rs`, and that a
//! collection leaves alone what an upload still needs is in `tests/garbage.rs`.

mod common;
#[allow(dead_code, reason = "this test does not start itself again")]
#[path = "common/strace.rs"]
mod strace;

use std::{
    collections::{BTreeMap, HashSet},
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::atomic::{AtomicUsize, Ordering},
    thread,
    time::{Duration, Instant, UNIX_EPOCH},
};

use blake3::{Hash, Hasher};
use client::Remote;
use common::{PASSWORD, Process, create_account, empty_folder};
use engine::{Content, FileId, Kind, Op, Tree};
use protocol::{Batch, Cursor, Refusal, Token};
use rusqlite::Connection;
use rustix::process::{Pid, Signal, kill_process};
use serde_json::{Value, json};
use server::Server;

const ROOT: &str = "00000000000000000000000000000000";

/// In seconds. Longer than any garbage stays.
const LATER: i64 = 100 * 24 * 60 * 60;

/// How many times [`User::step`] does something.
const STEPS: usize = 5;

type Files = BTreeMap<String, Content>;

fn content(bytes: &[u8]) -> Content {
    Content(blake3::hash(bytes).into())
}

fn some_bytes(name: &str, len: usize) -> Vec<u8> {
    let mut bytes = vec![0; len];
    let mut hasher = Hasher::new();
    hasher.update(name.as_bytes());
    hasher.finalize_xof().fill(&mut bytes);
    bytes
}

/// The server under strace from the start, with these arguments. `None` if it is killed before it listens.
fn start(folder: &Path, args: &[&str]) -> Option<Process> {
    let calls = format!("trace={}", strace::WRITES);
    let mut command = Command::new("strace");
    command.args(["-D", "-f", "-qq", "-o"]);
    command.arg(folder.with_extension("trace"));
    command.args(["-e", "signal=none", "-e", &calls]).args(args);
    command.args([env!("CARGO_BIN_EXE_lagune-server"), "serve"]);
    command.arg(folder).arg("127.0.0.1:0");
    Process::try_spawn(command)
}

/// The second one is the rest of a pause that began before strace came.
const PAUSES: &str = "clock_nanosleep,restart_syscall";

/// Starts the server, and strace for it when there is a line to read. Only a parent may do that.
const LATE_STRACE: &str = r#"
    trace=$1 calls=$2 args=$3
    shift 3
    "$@" &
    read -r _
    exec strace -f -o "$trace" -e signal=none -e "$calls" $args -p $! 2>"$trace.said"
"#;

/// A server that has started and opened the account before strace begins to count. So no kill is spent on
/// that. Ends with `kill -9`.
struct Traced {
    process: Process,
    server: Pid,
}

impl Traced {
    fn start(folder: &Path, token: &Token, args: &[&str], options: &[&str]) -> Self {
        let [trace, said] = ["trace", "trace.said"].map(|it| folder.with_extension(it));
        let _ = fs::remove_file(&said);
        let calls = format!("trace={},{PAUSES}", strace::WRITES);
        let mut command = Command::new("sh");
        command.args(["-c", LATE_STRACE, "sh"]).arg(trace);
        command.args([calls, args.join(" ")]).stdin(Stdio::piped());
        let mut process = Process::start_with(command, folder, "127.0.0.1:0", options);
        let remote = Remote::new(&process.url(), token);
        remote.sync(0, Cursor::START, &Batch::new()).unwrap();

        writeln!(process.child.stdin.take().unwrap()).unwrap();
        let server = loop {
            // For example `strace: Process 123 attached with 9 threads`.
            let said = fs::read_to_string(&said).unwrap_or_default();
            if let Some((_, rest)) = said.split_once("Process ")
                && let Some((server, _)) = rest.split_once(" attached")
            {
                break Pid::from_raw(server.parse().unwrap()).unwrap();
            }
            let ended = process.child.try_wait().unwrap();
            assert!(ended.is_none(), "{ended:?}: {said}");
            thread::sleep(Duration::from_millis(1));
        };
        Self { process, server }
    }
}

impl Drop for Traced {
    fn drop(&mut self) {
        // strace ends when the server is gone.
        if self.process.child.try_wait().unwrap().is_none() {
            let _ = kill_process(self.server, Signal::KILL);
            self.process.child.wait().unwrap();
        }
    }
}

/// strace counts the calls of each thread for itself. So this kills the first thread that comes to a number,
/// up to the highest one of any.
fn kills(trace: &str) -> Vec<String> {
    let mut counts = BTreeMap::<_, usize>::new();
    for line in trace.lines() {
        let (thread, call) = line.trim_start().split_once(' ').unwrap();
        // Not the end of one during which another thread did something, and not `???`: there the end of the
        // process was faster than strace.
        if let Some((call, _)) = call.trim_start().split_once('(')
            && !call.starts_with(['<', '?'])
        {
            *counts.entry((call, thread)).or_default() += 1;
        }
    }
    let mut most = BTreeMap::new();
    for ((call, _), count) in counts {
        let most = most.entry(call).or_insert(0);
        *most = count.max(*most);
    }
    most.retain(|call, _| !PAUSES.contains(call));
    let steps = most
        .into_iter()
        .flat_map(|(call, most)| (1..=most).map(move |step| (call, step)));
    steps
        .map(|(call, step)| format!("inject={call}:signal=KILL:when={step}"))
        .collect()
}

fn copy(from: &Path, to: &Path) {
    let _ = fs::remove_dir_all(to);
    let copied = Command::new("cp").arg("-r").args([from, to]).status();
    assert!(copied.unwrap().success());
}

fn copy_of_template(folder: &Path) {
    copy(&folder.with_file_name("template"), folder);
}

fn account(folder: &Path) -> PathBuf {
    let mut entries = fs::read_dir(folder).unwrap().map(|it| it.unwrap().path());
    entries.find(|path| path.is_dir()).unwrap()
}

/// Every operation until now. Fails if a version has only some of its chunks. Those of `gone` may have
/// none at all.
fn whole_journal(remote: &Remote, gone: &[Content]) -> Vec<Op> {
    let entries = remote.sync(0, Cursor::START, &Batch::new()).unwrap();
    let ops: Vec<_> = entries.into_iter().map(|(_, op)| op).collect();
    for content in ops.iter().filter_map(Op::content) {
        let Some(chunks) = remote.chunks(content).unwrap() else {
            assert!(gone.contains(&content), "a version is gone");
            continue;
        };
        let chunks = chunks.iter().map(|hash| remote.get(hash).unwrap());
        let bytes = chunks.collect::<Vec<_>>().concat();
        assert_eq!(blake3::hash(&bytes), content.0);
    }
    ops
}

fn files(ops: &[Op]) -> Files {
    let mut tree = Tree::default();
    for op in ops {
        tree.apply(op).unwrap();
    }
    let files = tree.iter().filter_map(|(_, node)| match node.kind {
        Kind::File(content) => Some((node.name.clone(), content)),
        Kind::Folder => None,
    });
    files.collect()
}

/// One with a computer and a browser.
struct User {
    token: Token,
    cookie: String,
    from_device: Vec<u8>,
    from_browser: Vec<u8>,
}

impl User {
    fn new(process: &Process) -> Self {
        let (_, token) = client::login(&process.url(), "ada", PASSWORD, "laptop").unwrap();
        let login = json!({ "name": "ada", "password": PASSWORD, "device": "browser" });
        let answer = ureq::post(format!("{}/web/login", process.url()))
            .header("sec-fetch-site", "same-origin")
            .header("content-type", "application/json")
            .send(login.to_string());
        let answer = answer.unwrap();
        let cookie = answer.headers()["set-cookie"].to_str().unwrap();
        Self {
            token,
            cookie: cookie.split(';').next().unwrap().into(),
            from_device: some_bytes("device", 3_000_000),
            from_browser: some_bytes("browser", 5_000_000),
        }
    }

    /// What there is before each step, and after the last one.
    fn states(&self) -> [Files; STEPS + 1] {
        let device = ("from the device".into(), content(&self.from_device));
        let browser = ("from the browser".into(), content(&self.from_browser));
        let both = Files::from([device.clone(), browser.clone()]);
        [
            Files::new(),
            Files::from([device.clone()]),
            both.clone(),
            Files::from([browser]),
            both,
            Files::from([device]),
        ]
    }

    /// What there is now.
    fn look(&self, process: &Process) -> Files {
        let remote = Remote::new(&process.url(), &self.token);
        files(&whole_journal(&remote, &[]))
    }

    /// Does the next one. An error if there is no answer.
    fn step(&self, process: &Process, step: usize, number: i64) -> Result<(), String> {
        match step {
            0 => {
                let sent = self.send(&Remote::new(&process.url(), &self.token), number);
                sent.map_err(|error| error.to_string())
            }
            1 => self.upload(process),
            2 => self.delete(process, 1),
            3 => {
                let deleted = self.ask(process, "deleted", None)?;
                let deletion = &deleted["files"][0]["deletion"];
                let undelete = json!({ "deletion": deletion });
                self.ask(process, "undelete", Some(&undelete)).map(drop)
            }
            _ => self.delete(process, 2),
        }
    }

    /// As a device does it with a new file: it sends only the chunks that the server says it does not have.
    fn send(&self, remote: &Remote, number: i64) -> Result<(), client::Error> {
        let chunks = storage::chunks(&*self.from_device).map(Result::unwrap);
        let chunks: Vec<_> = chunks.map(|it| (blake3::hash(&it), it)).collect();
        assert!(chunks.len() > 1);
        let op = Op::Create {
            id: FileId(1),
            parent: FileId::ROOT,
            name: "from the device".into(),
            kind: Kind::File(content(&self.from_device)),
        };
        let hashes = chunks.iter().map(|(hash, _)| *hash).collect();
        let batch = vec![(op, hashes)];
        // A refused request counts too.
        let numbers = [2 * number, 2 * number + 1];
        let mut result = remote.sync(numbers[0], Cursor::START, &batch);
        if let Err(client::Error::Refused(Refusal::Missing(missing))) = &result {
            for (_, chunk) in chunks.iter().filter(|(hash, _)| missing.contains(hash)) {
                remote.put(chunk)?;
            }
            result = remote.sync(numbers[1], Cursor::START, &batch);
        }
        assert_eq!(result?.len(), 1);
        Ok(())
    }

    fn upload(&self, process: &Process) -> Result<(), String> {
        let id = format!("{:032x}", 2);
        let place = json!({ "id": id, "parent": ROOT, "name": "from the browser" });
        let (mut start, size) = (0, self.from_browser.len());
        while start < size {
            let part = json!({ "upload": id, "start": start, "size": size });
            let end = size.min(start + 2_000_000);
            let request = ureq::post(format!("{}/web/part", process.url()))
                .header("sec-fetch-site", "same-origin")
                .header("cookie", &self.cookie)
                .header("lagune-account", "ada")
                .header("lagune-file", place.to_string())
                .header("lagune-part", part.to_string());
            let arrived = read(request.send(&self.from_browser[start..end]))?["arrived"].as_u64();
            let arrived = arrived.unwrap().try_into().unwrap();
            assert!(arrived > start, "{arrived} after {start}");
            start = arrived;
        }
        Ok(())
    }

    fn delete(&self, process: &Process, id: u128) -> Result<(), String> {
        let seen = &self.ask(process, &format!("folder/{ROOT}"), None)?["seen"];
        let delete = json!({ "id": format!("{id:032x}"), "seen": seen });
        self.ask(process, "delete", Some(&delete)).map(drop)
    }

    /// Only looks at something if there is no body.
    fn ask(&self, process: &Process, what: &str, body: Option<&Value>) -> Result<Value, String> {
        let url = format!("{}/web/{what}", process.url());
        read(match body {
            None => ureq::get(url)
                .header("sec-fetch-site", "same-origin")
                .header("cookie", &self.cookie)
                .header("lagune-account", "ada")
                .call(),
            Some(body) => ureq::post(url)
                .header("sec-fetch-site", "same-origin")
                .header("cookie", &self.cookie)
                .header("lagune-account", "ada")
                .header("content-type", "application/json")
                .send(body.to_string()),
        })
    }
}

type Answer = ureq::http::Response<ureq::Body>;

fn read(answer: Result<Answer, ureq::Error>) -> Result<Value, String> {
    let bytes = answer.and_then(|mut answer| answer.body_mut().read_to_vec());
    let bytes = bytes.map_err(|error| error.to_string())?;
    Ok(serde_json::from_slice(&bytes).unwrap())
}

/// Does one step after those before it, with these arguments for strace. Then the server is gone, and when it
/// starts again, the step must be there if there was an answer, and otherwise whole or not at all. The user
/// goes on from there. Returns whether there was no answer.
fn go_on(folder: &Path, user: &User, step: usize, args: &[&str]) -> bool {
    copy(&folder.with_file_name(format!("template-{step}")), folder);
    let states = user.states();
    let traced = Traced::start(folder, &user.token, args, &[]);
    let result = user.step(&traced.process, step, 1);
    drop(traced);
    let is_told = result.is_ok();

    let process = Process::start(folder);
    let there = user.look(&process);
    let done = step + usize::from(is_told || there == states[step + 1]);
    assert_eq!(there, states[done], "step {step}: {result:?}");
    for step in done..STEPS {
        user.step(&process, step, 2).unwrap();
    }
    assert_eq!(user.look(&process), states[STEPS]);
    !is_told
}

#[test]
fn what_the_server_confirmed_survives_a_kill_at_any_step() {
    let folder = empty_folder("server-kills");
    let template = folder.join("template-0");
    fs::create_dir(&template).unwrap();
    create_account(&template, "ada");
    let user = User::new(&Process::start(&template));
    for step in 0..STEPS {
        let [before, after] = [step, step + 1].map(|it| folder.join(format!("template-{it}")));
        copy(&before, &after);
        user.step(&Process::start(&after), step, 1).unwrap();
    }

    // The least number of kills between the first request of a step and its last answer.
    let least = [25, 30, 12, 12, 12];
    for (step, least) in least.into_iter().enumerate() {
        let first = folder.join("0");
        assert!(!go_on(&first, &user, step, &[]));
        let faults = kills(&fs::read_to_string(folder.join("0.trace")).unwrap());
        for call in ["pwrite64", "fsync", "writev"] {
            let is_it = |fault: &String| fault.starts_with(&format!("inject={call}:"));
            assert!(faults.iter().any(is_it), "no {call} in {faults:?}");
        }
        let killed = AtomicUsize::new(0);
        strace::try_all(&faults, |thread, fault| {
            let folder = folder.join(format!("{}", thread + 1));
            let is_killed = go_on(&folder, &user, step, &["-e", fault]);
            killed.fetch_add(is_killed.into(), Ordering::Relaxed);
        });
        // The threads do not share the work in the same way every time, and some of it is after the answer.
        let (killed, faults) = (killed.into_inner(), faults.len());
        println!("step {step}: no answer {killed} of {faults} times");
        assert!(killed >= least, "step {step}: {killed} of {faults}");
    }

    // And while it starts.
    let [first, last] = ["0".into(), format!("template-{STEPS}")].map(|it| folder.join(it));
    let check = |folder: &Path| {
        let there = user.look(&Process::start(folder));
        assert_eq!(there, user.states()[STEPS]);
    };
    copy(&last, &first);
    drop(start(&first, &[]).unwrap());
    check(&first);
    let faults = kills(&fs::read_to_string(folder.join("0.trace")).unwrap());
    assert!(faults.len() > 10, "{faults:?}");
    strace::try_all(&faults, |thread, fault| {
        let folder = folder.join(format!("{}", thread + 1));
        copy(&last, &folder);
        assert!(start(&folder, &["-e", fault]).is_none());
        check(&folder);
    });
}

/// The server removes versions that are old enough, and what an upload left behind. Wherever it is killed,
/// it never removes a chunk that a version still has, and nothing stays for ever.
#[test]
fn a_kill_while_old_versions_go_takes_nothing_else() {
    let folder = empty_folder("server-kills-trash");
    let template = folder.join("template");
    fs::create_dir(&template).unwrap();
    create_account(&template, "ada");
    let process = Process::start(&template);
    let (_, token) = client::login(&process.url(), "ada", PASSWORD, "laptop").unwrap();
    let remote = Remote::new(&process.url(), &token);
    let file = |id, chunks: &[&[u8]]| {
        let hashes: Vec<_> = chunks.iter().map(|it| remote.put(it).unwrap()).collect();
        (FileId(id), content(&chunks.concat()), hashes)
    };
    let create = |(id, content, hashes): (FileId, Content, Vec<Hash>)| {
        let op = Op::Create {
            id,
            parent: FileId::ROOT,
            name: id.0.to_string(),
            kind: Kind::File(content),
        };
        (op, hashes)
    };
    let kept = file(1, &[b"kept", b"shared"]);
    let before = file(2, &[b"before", b"shared"]);
    let after = file(2, &[b"after", b"too"]);
    let deleted = file(3, &[b"deleted", b"shared", b"for ever"]);
    let left_behind = remote.put(b"left behind").unwrap();
    let needed: HashSet<Hash> = [&kept, &after].iter().flat_map(|it| it.2.clone()).collect();
    let old = [&before, &deleted].into_iter().flat_map(|it| it.2.clone());
    let mut old: Vec<Hash> = old.filter(|hash| !needed.contains(hash)).collect();
    old.push(left_behind);
    let gone = [before.1, deleted.1];
    let expected = Files::from([("1".into(), kept.1), ("2".into(), after.1)]);
    let edit = Op::Edit {
        id: after.0,
        content: after.1,
    };
    let delete = Op::Delete { id: deleted.0 };
    let batch = vec![
        create(kept),
        create(before),
        create(deleted),
        (edit, after.2),
        (delete, Vec::new()),
    ];
    assert_eq!(remote.sync(1, Cursor::START, &batch).unwrap().len(), 5);
    drop(process);
    // As if all that had happened long ago, and the collection had seen it long ago too.
    let journal = Connection::open(account(&template).join("journal.sqlite")).unwrap();
    journal.execute("UPDATE journal SET time = 1", ()).unwrap();
    for hash in &old {
        let note = "INSERT INTO garbage VALUES (?1, 0)";
        journal.execute(note, [hash.as_bytes()]).unwrap();
    }
    drop(journal);

    // Every pause between two collections ends at once.
    let now = format!("inject={PAUSES}:retval=0");
    let collect = |folder: &Path, args: &[&str]| {
        copy_of_template(folder);
        let args = [&["-e", &now], args].concat();
        let is_there = |hash: &Hash| {
            let name = hash.to_string();
            account(folder).join(&name[..2]).join(&name).exists()
        };
        let mut traced = Traced::start(folder, &token, &args, &["30"]);
        let start = Instant::now();
        while old.iter().any(is_there) {
            if traced.process.child.try_wait().unwrap().is_some() {
                return true;
            }
            assert!(start.elapsed() < Duration::from_secs(60), "still there");
            thread::sleep(Duration::from_millis(5));
        }
        false
    };
    let check = |folder: &Path| {
        let process = Process::start(folder);
        let remote = Remote::new(&process.url(), &token);
        assert_eq!(files(&whole_journal(&remote, &gone)), expected);
        // What is in the trash can come back, and what cannot is not there.
        for file in remote.deleted().unwrap() {
            assert_eq!(file.path, "3");
            remote.restore(&file.path, file.version).unwrap();
            assert_eq!(files(&whole_journal(&remote, &gone)).len(), 3);
        }
    };
    let first = folder.join("0");
    assert!(!collect(&first, &[]));
    let trace = fs::read_to_string(folder.join("0.trace")).unwrap();
    // After that it only looks for more.
    let (trace, _) = trace.rsplit_once("unlink").unwrap();
    let faults = kills(&format!("{trace}unlink("));
    check(&first);
    let killed = AtomicUsize::new(0);
    strace::try_all(&faults, |thread, fault| {
        let folder = folder.join(format!("{}", thread + 1));
        let is_killed = collect(&folder, &["-e", fault]);
        killed.fetch_add(is_killed.into(), Ordering::Relaxed);
        let another = folder.with_extension("copy");
        copy(&folder, &another);
        check(&another);

        let server = Server::open(&account(&folder)).unwrap();
        let now: i64 = UNIX_EPOCH.elapsed().unwrap().as_secs().try_into().unwrap();
        for later in [LATER, 2 * LATER] {
            server.collect(now + later, Some(30)).unwrap();
        }
        assert_eq!(server.store.list().unwrap(), needed);
    });
    let (killed, faults) = (killed.into_inner(), faults.len());
    println!("killed {killed} of {faults} times");
    assert!(killed >= 12, "killed {killed} of {faults} times");
}
