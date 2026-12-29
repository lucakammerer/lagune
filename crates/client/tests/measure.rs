#![cfg(target_os = "macos")]
use std::{fs, io::Write, path::Path, thread, time::{Duration, Instant}};

use fsevents::Stream;

fn report(what: &str, mut times: Vec<Duration>) {
    times.sort();
    let sum: Duration = times.iter().sum();
    println!(
        "MEASURE {what}: n {} mean {:?} median {:?} p90 {:?} max {:?}",
        times.len(),
        sum / times.len() as u32,
        times[times.len() / 2],
        times[times.len() * 9 / 10],
        times[times.len() - 1]
    );
}

fn syncs(folder: &Path, count: usize) -> Vec<Duration> {
    fs::create_dir_all(folder).unwrap();
    let one = |number: usize| {
        let mut file = fs::File::create(folder.join(number.to_string())).unwrap();
        file.write_all(b"some").unwrap();
        let start = Instant::now();
        rustix::fs::fcntl_fullfsync(&file).unwrap();
        start.elapsed()
    };
    (0..count).map(one).collect()
}

fn flushes(folder: &Path, count: usize) -> Vec<Duration> {
    let _ = fs::remove_dir_all(folder);
    fs::create_dir_all(folder).unwrap();
    let stream = Stream::start(folder, Path::new("marker"), fsevents::now()).unwrap();
    let one = |number: usize| {
        fs::write(folder.join("file"), number.to_string()).unwrap();
        let start = Instant::now();
        if let Err(error) = stream.flush() {
            println!("MEASURE flush failed: {error}");
        }
        stream.wait(Duration::ZERO);
        start.elapsed()
    };
    (0..count).map(one).collect()
}

fn at_once(threads: usize, run: impl Fn(usize) -> Vec<Duration> + Sync) -> Vec<Duration> {
    thread::scope(|scope| {
        let run = &run;
        let all: Vec<_> = (0..threads).map(|it| scope.spawn(move || run(it))).collect();
        all.into_iter().flat_map(|it| it.join().unwrap()).collect()
    })
}

#[test]
fn measure() {
    for place in std::env::var("PLACES").unwrap().split(':') {
        let place = Path::new(place);
        for threads in [1, 4] {
            let times = at_once(threads, |it| syncs(&place.join(format!("sync{it}")), 50));
            report(&format!("fullsync {place:?} x{threads}"), times);
            let times = at_once(threads, |it| flushes(&place.join(format!("flush{it}")), 50));
            report(&format!("flush {place:?} x{threads}"), times);
        }
        let times = thread::scope(|scope| {
            let busy = scope.spawn(|| at_once(3, |it| syncs(&place.join(format!("both{it}")), 100)));
            let times = flushes(&place.join("flush"), 50);
            report(&format!("fullsync {place:?} x3 with a flush"), busy.join().unwrap());
            times
        });
        report(&format!("flush {place:?} with 3 syncing"), times);
    }
}

#[test]
fn deleted() {
    use rustix::fs::{CWD, Mode, OFlags, fstat, getpath, openat, stat};
    let place = std::env::var("PLACES").unwrap();
    let path = Path::new(place.split(':').next().unwrap()).join("deleted");
    for is_new in [false, true] {
        fs::create_dir_all(path.join("below")).unwrap();
        fs::write(path.join("file"), "").unwrap();
        let root = openat(CWD, &path, OFlags::RDONLY | OFlags::DIRECTORY, Mode::empty()).unwrap();
        for _ in 0..2 {
            let found = fstat(&root).unwrap();
            let by_number = format!("/.vol/{}/{}", found.st_dev, found.st_ino);
            println!(
                "MEASURE deleted: nlink {} path {:?} by number {:?}",
                found.st_nlink,
                getpath(&root),
                stat(by_number).map(|it| it.st_ino)
            );
            let _ = fs::remove_dir_all(&path);
            if is_new {
                fs::create_dir(&path).unwrap();
            }
        }
    }
}
