#![cfg(target_os = "macos")]

use std::{
    ffi::OsString,
    fs::{self, File},
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::{Duration, Instant},
};

use fsevents::{Event, Kind, Stream, database, now};

fn folder(name: &str) -> PathBuf {
    let path = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = fs::remove_dir_all(&path);
    fs::create_dir(&path).unwrap();
    path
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
    let path = folder("changes");
    let stream = Stream::start(&path, now()).unwrap();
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
    let path = folder("restart");
    let stream = Stream::start(&path, now()).unwrap();
    for name in ["before", "moved", "deleted"] {
        fs::write(path.join(name), "").unwrap();
    }
    wait_for(&stream, Kind::Changed, &["before", "moved", "deleted"]);
    let id = now();
    stream.flush();
    drop(stream);

    fs::write(path.join("between"), "").unwrap();
    fs::rename(path.join("moved"), path.join("there")).unwrap();
    fs::remove_file(path.join("deleted")).unwrap();

    let stream = Stream::start(&path, id).unwrap();
    let paths = ["between", "moved", "there", "deleted"];
    let mut events = wait_for(&stream, Kind::Changed, &paths);
    fs::write(path.join("after"), "").unwrap();
    events.extend(wait_for(&stream, Kind::Changed, &["after"]));
    let done = events.iter().filter(|event| event.kind == Kind::HistoryDone);
    assert_eq!(done.count(), 1, "{events:?}");
    assert!(events.iter().all(|event| event.id.is_none_or(|new| new > id)));
    assert!(events.iter().all(|event| event.path != Path::new("before")));
}

/// Without that a device with a state from another computer would hear nothing.
#[test]
fn an_id_that_was_never_given_means_reading_everything() {
    let path = folder("future");
    let stream = Stream::start(&path, u64::MAX - 1).unwrap();
    wait_for(&stream, Kind::Rescan, &[""]);
    fs::write(path.join("new"), "").unwrap();
    wait_for(&stream, Kind::Changed, &["new"]);
}

#[test]
fn after_a_flush_everything_is_there() {
    let path = folder("flush");
    let stream = Stream::start(&path, now()).unwrap();
    let mut late = Vec::new();
    for number in 0..500 {
        let name = number.to_string();
        fs::write(path.join(&name), "").unwrap();
        stream.flush();
        let events = stream.wait(Duration::ZERO);
        if events.iter().all(|event| event.path != Path::new(&name)) {
            late.push(number);
        }
    }
    assert!(late.is_empty(), "{late:?}");
}

/// In both forms, for the watched folder and in it. The path has to be the one that `read_dir` has.
#[test]
fn names_with_umlauts() {
    for (number, name) in ["Ä und ü", "A\u{308} und u\u{308}"].into_iter().enumerate() {
        let path = folder(&format!("umlauts-{number}")).join(name);
        fs::create_dir(&path).unwrap();
        let stream = Stream::start(&path, now()).unwrap();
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
            let stream = Stream::start(&path, now()).unwrap();
            // Some end at once, some in the middle of it.
            heard += stream.wait(Duration::from_millis(round % 5)).len();
        }
        is_over.store(true, Ordering::Relaxed);
        assert_ne!(heard, 0);
    });
}

#[test]
fn the_watched_folder_moves() {
    let path = folder("root").join("here");
    fs::create_dir(&path).unwrap();
    let stream = Stream::start(&path, now()).unwrap();
    fs::rename(&path, path.with_file_name("there")).unwrap();
    wait_for(&stream, Kind::RootChanged, &[""]);
}

fn hdiutil(arguments: &[&str], path: &Path) {
    let mut command = Command::new("hdiutil");
    let status = command.args(arguments).arg("-quiet").arg(path).status();
    assert!(status.unwrap().success());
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
    let path = folder("mount");
    let (image, place) = (path.join("image.dmg"), path.join("volume"));
    fs::create_dir(&place).unwrap();
    hdiutil(&["create", "-size", "10m", "-fs", "APFS"], &image);
    let stream = Stream::start(&path, now()).unwrap();
    let mountpoint = ["attach", "-nobrowse", "-mountpoint", place.to_str().unwrap()];
    hdiutil(&mountpoint, &image);
    let volume = Volume(place);
    wait_for(&stream, Kind::Mount, &["volume"]);
    let own = database(&path).unwrap();
    assert!(own.is_some());
    assert_ne!(database(&volume.0).unwrap(), own);
    drop(volume);
    wait_for(&stream, Kind::Mount, &["volume"]);
}
