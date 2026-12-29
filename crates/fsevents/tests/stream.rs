#![cfg(target_os = "macos")]

use std::{
    env,
    ffi::OsString,
    fs::{self, File},
    io::Write,
    path::{Path, PathBuf},
    process::Command,
    sync::{
        Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use fsevents::{Event, Kind, Stream, database, now};

/// One test after the other. All of them start and end streams, and during that a flush can miss something.
fn alone() -> MutexGuard<'static, ()> {
    static LOCK: Mutex<()> = Mutex::new(());
    LOCK.lock().unwrap_or_else(PoisonError::into_inner)
}

fn folder(name: &str) -> PathBuf {
    empty(Path::new(env!("CARGO_TARGET_TMPDIR")).join(name))
}

fn empty(path: PathBuf) -> PathBuf {
    let _ = fs::remove_dir_all(&path);
    fs::create_dir(&path).unwrap();
    path
}

fn start(path: &Path, since: u64) -> Stream {
    Stream::start(path, Path::new("marker"), since).unwrap()
}

/// Waits until there was one of these for each of the paths.
fn wait_for(stream: &Stream, kind: Kind, paths: &[&str]) -> Vec<Event> {
    let end = Instant::now() + Duration::from_secs(10);
    let mut events = Vec::new();
    let is_there = |events: &[Event], path: &&str| {
        let mut same = events.iter().filter(|event| event.kind == kind);
        same.any(|event| event.path == Path::new(path))
    };
    while !paths.iter().all(|path| is_there(&events, path)) {
        let left = end.saturating_duration_since(Instant::now());
        assert!(!left.is_zero(), "no {kind:?} for {paths:?}: {events:?}");
        events.extend(stream.wait(left));
    }
    events
}

#[test]
fn a_new_a_renamed_and_a_deleted_file() {
    let _alone = alone();
    let path = folder("changes");
    let stream = start(&path, now());
    fs::create_dir(path.join("folder")).unwrap();
    File::create(path.join("folder/new")).unwrap();
    wait_for(&stream, Kind::Changed, &["folder", "folder/new"]);
    fs::rename(path.join("folder/new"), path.join("renamed")).unwrap();
    wait_for(&stream, Kind::Changed, &["folder/new", "renamed"]);
    fs::write(path.join("renamed"), "content").unwrap();
    wait_for(&stream, Kind::Changed, &["renamed"]);
    fs::remove_file(path.join("renamed")).unwrap();
    wait_for(&stream, Kind::Changed, &["renamed"]);
}

#[test]
fn a_new_start_has_what_happened_in_between() {
    let _alone = alone();
    let path = folder("restart");
    let stream = start(&path, now());
    for name in ["before", "moved", "deleted"] {
        fs::write(path.join(name), "").unwrap();
    }
    wait_for(&stream, Kind::Changed, &["before", "moved", "deleted"]);
    let id = now();
    stream.flush().unwrap();
    drop(stream);

    fs::write(path.join("between"), "").unwrap();
    fs::rename(path.join("moved"), path.join("there")).unwrap();
    fs::remove_file(path.join("deleted")).unwrap();

    let stream = start(&path, id);
    let paths = ["between", "moved", "there", "deleted"];
    let mut events = wait_for(&stream, Kind::Changed, &paths);
    fs::write(path.join("after"), "").unwrap();
    events.extend(wait_for(&stream, Kind::Changed, &["after"]));
    let kinds = events.iter().map(|event| event.kind);
    assert_eq!(kinds.filter(|&kind| kind == Kind::HistoryDone).count(), 1);
    for event in events {
        assert!(event.id.is_none_or(|new| new > id), "{event:?}");
        assert_ne!(event.path, Path::new("before"));
    }
}

/// Without that a device with a state from another computer would hear nothing.
#[test]
fn an_id_that_was_never_given_means_reading_everything() {
    let _alone = alone();
    let path = folder("future");
    let stream = start(&path, u64::MAX - 1);
    wait_for(&stream, Kind::Rescan, &[""]);
    fs::write(path.join("new"), "").unwrap();
    wait_for(&stream, Kind::Changed, &["new"]);
}

/// As long as nobody starts or ends a stream, see [`Stream::flush`].
#[test]
fn after_a_flush_everything_is_there_and_nothing_about_it() {
    let _alone = alone();
    let path = folder("flush");
    let stream = start(&path, now());
    for round in 0..200 {
        let names: Vec<_> = (0..round % 20).map(|n| format!("{round}-{n}")).collect();
        for name in &names {
            fs::write(path.join(name), "").unwrap();
        }
        stream.flush().unwrap();
        let events = stream.wait(Duration::ZERO);
        for name in &names {
            let is_there = events.iter().any(|event| event.path == Path::new(name));
            assert!(is_there, "{name} is not in {events:?}");
        }
        let is_marker = |event: &Event| event.path.to_str().unwrap().starts_with("marker");
        assert!(!events.iter().any(is_marker), "{events:?}");
    }
}

/// It can be from a program that was killed when the ids were higher, and somebody deletes it.
#[test]
fn a_marker_of_somebody_else_does_not_end_a_flush() {
    let _alone = alone();
    let path = folder("other-marker");
    let stream = start(&path, now());
    let other = format!("marker{}", u64::MAX);
    fs::write(path.join(other), "").unwrap();
    stream.flush().unwrap();
    for number in 0..100 {
        fs::write(path.join(number.to_string()), "").unwrap();
    }
    stream.flush().unwrap();
    let events = stream.wait(Duration::ZERO);
    for number in 0..100 {
        let path = PathBuf::from(number.to_string());
        assert!(events.iter().any(|event| event.path == path), "{number}");
    }
}

/// So a scan can find such a change only when it looks at the file for another reason.
#[test]
fn what_is_written_is_reported_when_the_file_is_closed() {
    let _alone = alone();
    let path = folder("open");
    let stream = start(&path, now());
    let mut file = File::create(path.join("file")).unwrap();
    wait_for(&stream, Kind::Changed, &["file"]);
    stream.flush().unwrap();
    stream.wait(Duration::ZERO);
    file.write_all(b"content").unwrap();
    stream.flush().unwrap();
    assert_eq!(stream.wait(Duration::ZERO), []);
    drop(file);
    stream.flush().unwrap();
    let events = stream.wait(Duration::ZERO);
    assert!(events.iter().any(|event| event.path == Path::new("file")));
}

/// In both forms, for the watched folder and in it. The path has to be the one that `read_dir` has.
#[test]
fn names_with_umlauts() {
    let _alone = alone();
    for (number, name) in ["Ä und ü", "A\u{308} und u\u{308}"].into_iter().enumerate() {
        let path = folder(&format!("umlauts-{number}")).join(name);
        fs::create_dir(&path).unwrap();
        let stream = start(&path, now());
        fs::write(path.join("Größe"), "").unwrap();
        fs::write(path.join("Gro\u{308}ße 2"), "").unwrap();
        wait_for(&stream, Kind::Changed, &["Größe", "Gro\u{308}ße 2"]);
        let mut names: Vec<OsString> = Vec::new();
        for entry in fs::read_dir(&path).unwrap() {
            names.push(entry.unwrap().file_name());
        }
        names.sort();
        assert_eq!(names, ["Gro\u{308}ße 2", "Größe"]);
    }
}

#[test]
fn a_stream_can_end_while_events_arrive() {
    let _alone = alone();
    let path = folder("ends");
    let is_over = AtomicBool::new(false);
    thread::scope(|scope| {
        scope.spawn(|| {
            for number in 0.. {
                if is_over.load(Ordering::Relaxed) {
                    break;
                }
                fs::write(path.join((number % 100).to_string()), "").unwrap();
            }
        });
        let mut heard = 0;
        for round in 0..500 {
            let stream = start(&path, now());
            // Some end at once, some in the middle of it.
            heard += stream.wait(Duration::from_millis(round % 5)).len();
        }
        is_over.store(true, Ordering::Relaxed);
        assert_ne!(heard, 0);
    });
}

#[test]
fn the_watched_folder_moves() {
    let _alone = alone();
    let path = folder("root").join("here");
    fs::create_dir(&path).unwrap();
    let stream = start(&path, now());
    fs::rename(&path, path.with_file_name("there")).unwrap();
    wait_for(&stream, Kind::RootChanged, &[""]);
}

fn hdiutil(arguments: &[&str], path: &Path) {
    let mut command = Command::new("hdiutil");
    let output = command.args(arguments).arg(path).output().unwrap();
    assert!(output.status.success(), "{arguments:?}: {output:?}");
}

/// Unmounts it also if the test fails.
struct Volume(PathBuf);

impl Drop for Volume {
    fn drop(&mut self) {
        hdiutil(&["detach", "-force"], &self.0);
    }
}

#[test]
fn a_volume_is_mounted_in_the_folder() {
    let _alone = alone();
    // Only the owner of a folder can mount something there, and the volume of the other tests on GitHub
    // knows no owners.
    let path = empty(env::temp_dir().join("lagune-fsevents-mount"));
    let (image, place) = (path.join("image.dmg"), path.join("volume"));
    fs::create_dir(&place).unwrap();
    hdiutil(&["create", "-size", "10m", "-fs", "APFS"], &image);
    let stream = start(&path, now());
    let place_name = place.to_str().unwrap();
    hdiutil(&["attach", "-nobrowse", "-mountpoint", place_name], &image);
    let volume = Volume(place);
    wait_for(&stream, Kind::Mount, &["volume"]);
    let own = database(&path).unwrap();
    assert!(own.is_some());
    assert_ne!(database(&volume.0).unwrap(), own);
    drop(volume);
    wait_for(&stream, Kind::Mount, &["volume"]);
    fs::remove_dir_all(&path).unwrap();
}
