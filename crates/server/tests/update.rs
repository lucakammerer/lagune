//! The program `lagune` of 0.1.0 with this server. `./gate.sh update` loads it, because nobody has to update
//! both at the same time.

mod common;

use std::{
    env, fs,
    io::Write,
    path::Path,
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

use client::Remote;
use common::{PASSWORD, Process, create_account, empty_folder};
use engine::{FileId, Kind, Op};
use protocol::{Batch, Cursor, encode};

const FOLDERS: u128 = 5_000;

fn wait_until(problem: &str, mut is_so: impl FnMut() -> bool) {
    let start = Instant::now();
    while !is_so() {
        assert!(start.elapsed() < Duration::from_secs(60), "{problem}");
        thread::sleep(Duration::from_millis(50));
    }
}

fn folder(id: u128, name: String) -> Op {
    let (id, parent, kind) = (FileId(id), FileId::ROOT, Kind::Folder);
    Op::Create {
        id,
        parent,
        name,
        kind,
    }
}

/// The first answer is so long that it comes in many parts.
#[test]
fn the_program_of_0_1_0_still_syncs() {
    let program = env::var_os("LAGUNE_0_1_0").expect("`./gate.sh update` says where it is");
    let place = empty_folder("update");
    let [data, state, synced] = ["data", "state", "synced"].map(|name| place.join(name));
    fs::create_dir(&data).unwrap();
    fs::create_dir(&synced).unwrap();
    create_account(&data, "ada");
    let server = Process::start(&data);
    let (_, token) = client::login(&server.url(), "ada", PASSWORD, "new").unwrap();
    let new = Remote::new(&server.url(), &token);
    let folders = (1..=FOLDERS).map(|id| (folder(id, format!("{id:0240}")), Vec::new()));
    let folders = new.sync(1, Cursor::START, &folders.collect()).unwrap();
    assert!(encode(&folders).len() > 1024 * 1024);

    let old = |args: &[&Path]| {
        let mut command = Command::new(&program);
        command.env("XDG_STATE_HOME", &state).args(args);
        command
    };
    let mut login = old(&["login", &server.url(), "ada", "old"].map(Path::new));
    let mut login = login.stdin(Stdio::piped()).spawn().unwrap();
    writeln!(login.stdin.take().unwrap(), "{PASSWORD}").unwrap();
    assert!(login.wait().unwrap().success());
    let _syncs = Process {
        child: old(&["sync".as_ref(), &synced]).spawn().unwrap(),
        address: String::new(),
    };
    let count = || fs::read_dir(&synced).unwrap().count() as u128;
    wait_until("it does not get all of them", || count() >= FOLDERS);

    // At once, so that this is one change.
    fs::write(place.join("file"), "bytes").unwrap();
    fs::rename(place.join("file"), synced.join("from the old one")).unwrap();
    let mut journal = Vec::new();
    wait_until("nothing comes from it", || {
        journal = new.sync(0, Cursor::START, &Batch::new()).unwrap();
        journal.len() > folders.len()
    });
    let (_, last) = journal.last().unwrap();
    assert!(matches!(last, Op::Create { name, .. } if name == "from the old one"));
    let seen = journal
        .iter()
        .fold(Cursor::START, |seen, it| seen.after(it));
    let one = vec![(folder(FOLDERS + 1, "from the new one".into()), Vec::new())];
    assert_eq!(new.sync(2, seen, &one).unwrap().len(), 1);
    let there = synced.join("from the new one");
    wait_until("nothing comes to it", || there.exists());
}
