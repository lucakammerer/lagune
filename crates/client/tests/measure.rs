#![cfg(target_os = "macos")]
//! Temporary: are events that a flush misses late, or lost?

use std::{
    env, fs,
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::{Duration, Instant},
};

use fsevents::{Event, Kind, Stream, now};

fn missing(names: &[String], events: &[Event]) -> Vec<String> {
    if events.iter().any(|event| event.kind == Kind::Rescan) {
        return Vec::new();
    }
    let is_missing = |name: &&String| !events.iter().any(|event| event.path == Path::new(name));
    names.iter().filter(is_missing).cloned().collect()
}

fn check(what: &str, stream: &Stream, names: &[String], before: u64, counts: &mut [usize; 4]) {
    let start = Instant::now();
    stream.flush().unwrap();
    let mut events = stream.wait(Duration::ZERO);
    counts[0] += 1;
    let first = missing(names, &events);
    if first.is_empty() {
        return;
    }
    counts[1] += 1;
    let ids = |events: &[Event]| -> Vec<(PathBuf, u64, Kind)> {
        let id = |event: &Event| event.id.unwrap_or(0) - before.min(event.id.unwrap_or(0));
        events.iter().map(|event| (event.path.clone(), id(event), event.kind)).collect()
    };
    println!("{what}: missing {first:?} after {:?}, has {:?}", start.elapsed(), ids(&events));
    let more = stream.wait(Duration::from_millis(5));
    println!("  without a flush after {:?}: {:?}", start.elapsed(), ids(&more));
    events.extend(more);
    stream.flush().unwrap();
    let more = stream.wait(Duration::ZERO);
    println!("  second flush after {:?}: {:?}", start.elapsed(), ids(&more));
    events.extend(more);
    if missing(names, &events).is_empty() {
        return;
    }
    counts[2] += 1;
    while start.elapsed() < Duration::from_secs(5) {
        let more = stream.wait(Duration::from_millis(500));
        if !more.is_empty() {
            println!("  later after {:?}: {:?}", start.elapsed(), ids(&more));
        }
        events.extend(more);
        if missing(names, &events).is_empty() {
            return;
        }
    }
    counts[3] += 1;
    println!("  lost: {:?}", missing(names, &events));
}

#[test]
fn late_or_lost() {
    let run = |thread: usize| {
        let path = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("measure-{thread}"));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        let stream = Stream::start(&path, Path::new("marker"), now()).unwrap();
        let (mut created, mut moved) = ([0; 4], [0; 4]);
        let start = Instant::now();
        let mut round = 0;
        while start.elapsed() < Duration::from_secs(480) {
            round += 1;
            let old: Vec<_> = (0..round % 20).map(|n| format!("{round}-{n}")).collect();
            let new: Vec<_> = old.iter().map(|name| format!("{name}-new")).collect();
            let before = now();
            for name in &old {
                fs::write(path.join(name), "").unwrap();
            }
            check("created", &stream, &old, before, &mut created);
            let before = now();
            for (old, new) in old.iter().zip(&new) {
                fs::rename(path.join(old), path.join(new)).unwrap();
            }
            check("moved", &stream, &new, before, &mut moved);
            for name in &new {
                fs::remove_file(path.join(name)).unwrap();
            }
            stream.flush().unwrap();
            stream.wait(Duration::ZERO);
        }
        println!("{thread}: flushes, missing, also after a second flush, lost: created {created:?}, moved {moved:?}");
    };
    let is_over = AtomicBool::new(false);
    thread::scope(|scope| {
        match env::var("LOAD").as_deref() {
            Ok("streams") => {
                scope.spawn(|| end_streams(&is_over));
                scope.spawn(|| write(&is_over));
            }
            _ => {
                scope.spawn(|| mount(&is_over));
            }
        }
        let threads: Vec<_> = (0..4).map(|thread| scope.spawn(move || run(thread))).collect();
        for thread in threads {
            thread.join().unwrap();
        }
        is_over.store(true, Ordering::Relaxed);
    });
}

fn ends() -> PathBuf {
    let path = Path::new(env!("CARGO_TARGET_TMPDIR")).join("measure-ends");
    fs::create_dir_all(&path).unwrap();
    path
}

fn write(is_over: &AtomicBool) {
    let path = ends();
    for number in 0.. {
        if is_over.load(Ordering::Relaxed) {
            return;
        }
        fs::write(path.join((number % 100).to_string()), "").unwrap();
    }
}

fn end_streams(is_over: &AtomicBool) {
    let path = ends();
    let mut rounds = 0;
    while !is_over.load(Ordering::Relaxed) {
        let stream = Stream::start(&path, Path::new("marker"), now()).unwrap();
        stream.wait(Duration::from_millis(rounds % 5));
        rounds += 1;
    }
    println!("{rounds} streams");
}

fn mount(is_over: &AtomicBool) {
    let path = env::temp_dir().join("lagune-measure-mount");
    let _ = fs::remove_dir_all(&path);
    let (image, place) = (path.join("image.dmg"), path.join("volume"));
    fs::create_dir_all(&place).unwrap();
    let hdiutil = |arguments: &[&str], path: &Path| {
        Command::new("hdiutil").args(arguments).arg(path).output().unwrap().status.success()
    };
    println!("image: {}", hdiutil(&["create", "-size", "10m", "-fs", "APFS"], &image));
    let mut rounds = [0; 2];
    while !is_over.load(Ordering::Relaxed) {
        let place_name = place.to_str().unwrap();
        rounds[0] += usize::from(hdiutil(&["attach", "-nobrowse", "-mountpoint", place_name], &image));
        rounds[1] += usize::from(hdiutil(&["detach", "-force"], &place));
    }
    println!("mounted and unmounted: {rounds:?}");
}
