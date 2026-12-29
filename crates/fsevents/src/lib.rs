//! What macOS says about changes in a folder, also about those from before the program started.
//! Empty on other systems.
#![cfg(target_os = "macos")]

mod sys;

use std::{
    ffi::{CStr, CString, OsStr, c_char, c_void},
    fs::{self, File},
    io, mem,
    os::{macos::fs::MetadataExt, unix::ffi::OsStrExt},
    path::{Path, PathBuf},
    ptr, slice, str,
    sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError},
    time::{Duration, Instant},
};

/// If nobody takes the events, more than these become a single [`Kind::Rescan`].
const LIMIT: usize = 1 << 16;
/// How many seconds the system may collect changes before it tells us.
const LATENCY: f64 = 0.1;
/// It takes some milliseconds. After this time something is wrong.
const FLUSH_LIMIT: Duration = Duration::from_secs(10);
/// How long a flush waits for one marker before it creates the next.
const MARKER_LIMIT: Duration = Duration::from_millis(200);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Event {
    /// Below the watched folder, which itself is empty. The spelling is the one of the system.
    pub path: PathBuf,
    /// A stream that starts with it has everything that came later. Not every event has one.
    pub id: Option<u64>,
    pub kind: Kind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// This file or folder was created, changed, moved or deleted. A move has an event for each of its
    /// places, and a folder that moves has none for what is in it. What a program writes into a file is
    /// reported when it closes the file.
    Changed,
    /// Events were lost. Anything in this folder can have changed, at any depth.
    Rescan,
    /// The watched folder, or one that it is in, was moved or deleted.
    RootChanged,
    /// A volume was mounted or unmounted here.
    Mount,
    /// What comes now happened after the start of the stream. Every stream says this once.
    HistoryDone,
    /// The ids start again, so those from before mean nothing.
    IdsWrapped,
}

/// The id of the last event on this computer. Whoever stores it, then calls [`Stream::flush`] and handles
/// what [`Stream::wait`] returns, can start there the next time. What the flush missed has a higher id.
pub fn now() -> u64 {
    // SAFETY: It takes nothing and can be called at any time.
    unsafe { sys::FSEventsGetCurrentEventId() }
}

/// Which list of events the volume of this file has. If it is another one than before, or if there is none,
/// ids from before mean nothing, and everything has to be read. It stays the same on a disk that was at another
/// computer, although the ids from there can be lower.
pub fn database(path: &Path) -> io::Result<Option<[u8; 16]>> {
    let device = fs::metadata(path)?.st_dev() as i32;
    // SAFETY: Any number is allowed. The result is ours, or null.
    let uuid = unsafe { sys::FSEventsCopyUUIDForDevice(device) };
    if uuid.is_null() {
        return Ok(None);
    }
    // SAFETY: It is a UUID that nobody has released yet, and it is not used afterwards.
    let bytes = unsafe {
        let bytes = sys::CFUUIDGetUUIDBytes(uuid);
        sys::CFRelease(uuid);
        bytes
    };
    Ok(Some(bytes.0))
}

/// Watches a folder with everything in it until it is dropped.
pub struct Stream {
    stream: sys::Stream,
    queue: sys::Queue,
    /// The callback has a pointer to it.
    shared: Arc<Shared>,
}

// SAFETY: Nothing in it belongs to a thread. The system allows all calls from any of them, and the callback
// shares only `shared`, which is `Sync`.
unsafe impl Send for Stream {}

impl Stream {
    /// Everything with a later id than `since` is reported, see [`now`]. In the folder, [`Stream::flush`]
    /// creates files that are called `marker` with a number behind it, and there are no events about these.
    pub fn start(path: &Path, marker: &Path, since: u64) -> io::Result<Self> {
        Self::with_limit(path, marker, since, LIMIT)
    }

    fn with_limit(path: &Path, marker: &Path, since: u64, limit: usize) -> io::Result<Self> {
        // The events have the real path.
        let root = fs::canonicalize(path)?;
        let paths = array_of(&root)?;
        let now = now();
        let mut events = Vec::new();
        if since > now {
            // It is not from this computer, or from before the ids started again. The system would say nothing
            // until it gets there.
            events.push(Event {
                path: PathBuf::new(),
                id: Some(now),
                kind: Kind::Rescan,
            });
        }
        let shared = Arc::new(Shared {
            root,
            marker: marker.into(),
            limit,
            state: Mutex::new(State {
                events,
                ..State::default()
            }),
            arrived: Condvar::new(),
        });
        let context = sys::Context {
            version: 0,
            info: Arc::as_ptr(&shared).cast_mut().cast(),
            retain: ptr::null(),
            release: ptr::null(),
            copy_description: ptr::null(),
        };
        // SAFETY: `paths` is an array of strings, which the stream copies, as it does with `context`.
        // `callback` has the right signature, and `shared` lives longer than the stream, see `drop`.
        let stream = unsafe {
            let stream = sys::FSEventStreamCreate(
                ptr::null(),
                callback,
                &context,
                paths,
                since.min(now),
                LATENCY,
                sys::NO_DEFER | sys::WATCH_ROOT | sys::FILE_EVENTS,
            );
            sys::CFRelease(paths);
            stream
        };
        if stream.is_null() {
            return Err(io::Error::other("the system cannot watch this folder"));
        }
        // SAFETY: The name ends with a zero, and no attributes means that it runs one thing after the other.
        let queue = unsafe { sys::dispatch_queue_create(c"fsevents".as_ptr(), ptr::null()) };
        // SAFETY: Both were just created. A stream that has a queue may be started.
        let is_started = unsafe {
            sys::FSEventStreamSetDispatchQueue(stream, queue);
            sys::FSEventStreamStart(stream)
        };
        if is_started == 0 {
            // SAFETY: It has a queue, but no callback runs, because it is not started. For the same reason it
            // must not be stopped. Nobody uses either of them afterwards.
            unsafe {
                sys::FSEventStreamInvalidate(stream);
                sys::FSEventStreamRelease(stream);
                sys::dispatch_release(queue);
            }
            return Err(io::Error::other("the system does not watch this folder"));
        }
        Ok(Self {
            stream,
            queue,
            shared,
        })
    }

    /// Takes all events that are there. If there are none, it waits for one, but not longer than `timeout`.
    pub fn wait(&self, timeout: Duration) -> Vec<Event> {
        let mut state = self.wait_while(timeout, |state| state.events.is_empty());
        mem::take(&mut state.events)
    }

    /// Afterwards [`Stream::wait`] has what happened before, unless some program starts or ends a stream at the
    /// same time. Then the system can hold back some events, and in all measurements the next flush had them. So
    /// if there is no event, something can still have happened. Whoever would lose something by that has to look
    /// at the disk first. What another program is just doing can be visible before there is an event about it.
    ///
    /// If this fails, nobody knows what is missing, and everything has to be read.
    pub fn flush(&self) -> io::Result<()> {
        let start = Instant::now();
        // The event of a marker can be among those that the system dropped. That of the next one comes after
        // the event that says so.
        while start.elapsed() + MARKER_LIMIT <= FLUSH_LIMIT {
            if self.flush_once()? {
                return Ok(());
            }
        }
        Err(io::ErrorKind::TimedOut.into())
    }

    /// False if the event of its marker did not come.
    fn flush_once(&self) -> io::Result<bool> {
        // The system only sends on what it has already heard from the kernel, and the newest changes are not
        // among that. They nearly always come in order, so they are there when that of the marker is.
        let mut state = self.shared.state();
        let number = now().max(state.last_marker + 1);
        state.last_marker = number;
        drop(state);
        let mut marker = self.shared.marker.clone().into_os_string();
        marker.push(number.to_string());
        let marker = self.shared.root.join(marker);
        match File::create_new(&marker) {
            // A killed program left it here. The next one has another number.
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => return Ok(false),
            result => result?,
        };
        let start = Instant::now();
        let is_done = loop {
            // SAFETY: The stream is started, and this is not its queue, on which only `callback` and `stop`
            // run.
            unsafe { sys::FSEventStreamFlushSync(self.stream) };
            let is_missing = |state: &mut State| state.seen_marker != number;
            let is_done = !is_missing(&mut self.wait_while(Duration::from_millis(5), is_missing));
            if is_done || start.elapsed() > MARKER_LIMIT {
                break is_done;
            }
        };
        fs::remove_file(&marker)?;
        Ok(is_done)
    }

    fn wait_while(
        &self,
        timeout: Duration,
        condition: impl FnMut(&mut State) -> bool,
    ) -> MutexGuard<'_, State> {
        let state = self.shared.state();
        let arrived = &self.shared.arrived;
        let result = arrived.wait_timeout_while(state, timeout, condition);
        result.unwrap_or_else(PoisonError::into_inner).0
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        // SAFETY: `stop` gets the stream that it expects. It runs on the queue, so no callback runs at the
        // same time, and after it none does. Only then `shared` goes. Nobody uses either of them afterwards.
        unsafe {
            sys::dispatch_sync_f(self.queue, self.stream, stop);
            sys::dispatch_release(self.queue);
        }
    }
}

struct Shared {
    root: PathBuf,
    marker: PathBuf,
    limit: usize,
    state: Mutex<State>,
    arrived: Condvar,
}

#[derive(Default)]
struct State {
    events: Vec<Event>,
    /// The numbers of the last file that `flush` created, and of the last one with an event.
    last_marker: u64,
    seen_marker: u64,
}

impl Shared {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn number_of_marker(&self, path: &Path) -> Option<u64> {
        let marker = self.marker.as_os_str().as_bytes();
        let number = path.as_os_str().as_bytes().strip_prefix(marker)?;
        str::from_utf8(number).ok()?.parse().ok()
    }

    fn add(&self, state: &mut State, path: &[u8], flags: u32, id: u64) {
        let path = Path::new(OsStr::from_bytes(path));
        let below = path.strip_prefix(&self.root).ok();
        // An id of 0 is none, and that of `HistoryDone` has no meaning.
        let id = Some(id).filter(|&id| id != 0 && flags & sys::HISTORY_DONE == 0);
        for (flag, kind) in [
            (sys::IDS_WRAPPED, Kind::IdsWrapped),
            (sys::MUST_SCAN | sys::DROPPED, Kind::Rescan),
            (sys::ROOT_CHANGED, Kind::RootChanged),
            (sys::MOUNT, Kind::Mount),
            (sys::HISTORY_DONE, Kind::HistoryDone),
        ] {
            if flags & flag != 0 {
                // Whoever dropped events does not know where.
                let path = below.filter(|_| flags & sys::DROPPED == 0);
                let path = path.unwrap_or(Path::new("")).into();
                self.push(&mut state.events, Event { path, id, kind });
            }
        }
        if let Some(number) = below.and_then(|path| self.number_of_marker(path)) {
            // The event of an older one can come late, and one from another program can have any number.
            if number == state.last_marker {
                state.seen_marker = number;
            }
        } else if flags == 0 || flags >= sys::ITEM {
            let (path, kind) = match below {
                Some(path) => (path.into(), Kind::Changed),
                // It has another name for our folder, so we do not know where in it this is.
                None => (PathBuf::new(), Kind::Rescan),
            };
            self.push(&mut state.events, Event { path, id, kind });
        }
    }

    fn push(&self, events: &mut Vec<Event>, event: Event) {
        if events.len() >= self.limit {
            let everything = |kind, id| Event {
                path: PathBuf::new(),
                id,
                kind,
            };
            let last = events.iter().rev().find_map(|event| event.id);
            let mut kept = vec![everything(Kind::Rescan, last)];
            for kind in [
                Kind::IdsWrapped,
                Kind::RootChanged,
                Kind::Mount,
                Kind::HistoryDone,
            ] {
                if events.iter().any(|event| event.kind == kind) {
                    kept.push(everything(kind, None));
                }
            }
            *events = kept;
        }
        events.push(event);
    }
}

/// Nothing in it can panic, and if it did, the program would end here instead of unwinding into the system.
unsafe extern "C" fn callback(
    _stream: sys::Stream,
    shared: *mut c_void,
    count: usize,
    paths: *mut c_void,
    flags: *const u32,
    ids: *const u64,
) {
    if count == 0 {
        return;
    }
    // SAFETY: `shared` is what `with_limit` gave the stream, and `drop` keeps it until the last callback is
    // over. The system promises three arrays with `count` elements, which stay until this returns. The paths
    // are C strings, because the stream was created without `UseCFTypes`.
    let (shared, paths, flags, ids) = unsafe {
        (
            &*shared.cast::<Shared>(),
            slice::from_raw_parts(paths.cast::<*const c_char>(), count),
            slice::from_raw_parts(flags, count),
            slice::from_raw_parts(ids, count),
        )
    };
    let mut state = shared.state();
    for ((&path, &flags), &id) in paths.iter().zip(flags).zip(ids) {
        // SAFETY: See above.
        let path = unsafe { CStr::from_ptr(path) };
        shared.add(&mut state, path.to_bytes(), flags, id);
    }
    drop(state);
    shared.arrived.notify_all();
}

unsafe extern "C" fn stop(stream: *mut c_void) {
    // SAFETY: `drop` calls it once, with a stream that has a queue. Nobody uses the stream afterwards.
    unsafe {
        sys::FSEventStreamStop(stream);
        sys::FSEventStreamInvalidate(stream);
        sys::FSEventStreamRelease(stream);
    }
}

/// The caller has to release it.
fn array_of(path: &Path) -> io::Result<sys::Object> {
    let path = CString::new(path.as_os_str().as_bytes())?;
    // SAFETY: `path` ends with a zero. The array gets one element and keeps it, so ours can go.
    unsafe {
        let string = sys::CFStringCreateWithFileSystemRepresentation(ptr::null(), path.as_ptr());
        if string.is_null() {
            return Err(io::Error::other("the system does not take this path"));
        }
        let callbacks = &raw const sys::kCFTypeArrayCallBacks;
        let array = sys::CFArrayCreate(ptr::null(), &string, 1, callbacks);
        sys::CFRelease(string);
        if array.is_null() {
            return Err(io::Error::other("the system has no memory"));
        }
        Ok(array)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Without that they start and end streams at the same time, and then a flush can miss something.
    static ALONE: Mutex<()> = Mutex::new(());

    #[test]
    fn too_many_events_become_one_that_says_so() {
        let _alone = ALONE.lock().unwrap_or_else(PoisonError::into_inner);
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/tmp/too-many");
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        let start = now();
        let stream = Stream::with_limit(&path, Path::new("marker"), start, 8).unwrap();
        for number in 0..100 {
            fs::write(path.join(number.to_string()), "").unwrap();
        }
        stream.flush().unwrap();
        let events = stream.wait(Duration::ZERO);
        assert!(events.len() <= 8, "{events:?}");
        assert_eq!(events[0].kind, Kind::Rescan, "{events:?}");
        assert_eq!(events[0].path, Path::new(""));
        assert!(events[0].id.unwrap() > start);
        // It was among the first ones, and somebody can wait for it.
        assert!(events.iter().any(|event| event.kind == Kind::HistoryDone));
        fs::write(path.join("later"), "").unwrap();
        stream.flush().unwrap();
        let events = stream.wait(Duration::ZERO);
        assert!(events.iter().any(|event| event.path == Path::new("later")));
    }

    #[test]
    fn a_marker_that_was_left_behind_stays_as_it_is() {
        let _alone = ALONE.lock().unwrap_or_else(PoisonError::into_inner);
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/tmp/left-behind");
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        let stream = Stream::start(&path, Path::new("marker"), now()).unwrap();
        // The next number is then known.
        stream.shared.state().last_marker = 1 << 62;
        let left = path.join(format!("marker{}", (1_u64 << 62) + 1));
        fs::write(&left, "content").unwrap();
        stream.flush().unwrap();
        assert_eq!(fs::read(&left).unwrap(), b"content");
        assert_eq!(fs::read_dir(&path).unwrap().count(), 1);
    }

    /// The system does this only when it has too much to do, so no test can wait for it.
    #[test]
    fn lost_events_say_what_has_to_be_read() {
        let shared = Shared {
            root: "/root".into(),
            marker: "marker".into(),
            limit: LIMIT,
            state: Mutex::default(),
            arrived: Condvar::new(),
        };
        let kernel_dropped = sys::MUST_SCAN | 0x04;
        for (path, flags, expected) in [
            ("/root/a", sys::MUST_SCAN, ("a", Kind::Rescan)),
            ("/root/a", kernel_dropped, ("", Kind::Rescan)),
            ("/", kernel_dropped, ("", Kind::Rescan)),
            ("/ROOT/a", sys::ITEM, ("", Kind::Rescan)),
            ("/root/a", sys::ITEM, ("a", Kind::Changed)),
        ] {
            let mut state = shared.state();
            shared.add(&mut state, path.as_bytes(), flags, 1);
            let events = mem::take(&mut state.events);
            assert_eq!(events.len(), 1, "{path}");
            assert_eq!(events[0].path, Path::new(expected.0), "{path}");
            assert_eq!(events[0].kind, expected.1, "{path}");
        }
    }
}
