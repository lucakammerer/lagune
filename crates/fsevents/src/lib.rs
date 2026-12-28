//! What macOS says about changes in a folder, also about those from before the program started.
//! Empty on other systems.
#![cfg(target_os = "macos")]

mod sys;

use std::{
    ffi::{CStr, CString, OsStr, c_char, c_void},
    fs, io, mem,
    os::{macos::fs::MetadataExt, unix::ffi::OsStrExt},
    path::{Path, PathBuf},
    ptr, slice,
    sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError},
    time::Duration,
};

/// If nobody takes the events, more than these become a single [`Kind::Rescan`].
const LIMIT: usize = 1 << 16;
/// How many seconds the system may collect changes before it tells us.
const LATENCY: f64 = 0.1;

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
    /// places, and a folder that moves has none for what is in it.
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
/// what [`Stream::wait`] returns, can start there the next time.
pub fn now() -> u64 {
    // SAFETY: It takes nothing and can be called at any time.
    unsafe { sys::FSEventsGetCurrentEventId() }
}

/// Which list of events the volume of this file has. If it is another one than before, or if there is none,
/// ids from before mean nothing, and everything has to be read.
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
    /// Everything with a later id than `since` is reported, see [`now`].
    pub fn start(path: &Path, since: u64) -> io::Result<Self> {
        Self::with_limit(path, since, LIMIT)
    }

    fn with_limit(path: &Path, since: u64, limit: usize) -> io::Result<Self> {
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
            limit,
            events: Mutex::new(events),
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
        let result = Self {
            stream,
            queue,
            shared,
        };
        // SAFETY: Both were just created. A stream that has a queue may be started.
        let is_started = unsafe {
            sys::FSEventStreamSetDispatchQueue(stream, queue);
            sys::FSEventStreamStart(stream)
        };
        if is_started == 0 {
            return Err(io::Error::other("the system does not watch this folder"));
        }
        Ok(result)
    }

    /// Takes all events that are there. If there are none, it waits for one, but not longer than `timeout`.
    pub fn wait(&self, timeout: Duration) -> Vec<Event> {
        let events = self.shared.events();
        let arrived = &self.shared.arrived;
        let result = arrived.wait_timeout_while(events, timeout, |events| events.is_empty());
        let (mut events, _) = result.unwrap_or_else(PoisonError::into_inner);
        mem::take(&mut *events)
    }

    /// Afterwards [`Stream::wait`] has everything that happened before.
    pub fn flush(&self) {
        // SAFETY: The stream is started, and this is not its queue, on which only `callback` and `stop` run.
        unsafe { sys::FSEventStreamFlushSync(self.stream) }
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
    limit: usize,
    events: Mutex<Vec<Event>>,
    arrived: Condvar,
}

impl Shared {
    fn events(&self) -> MutexGuard<'_, Vec<Event>> {
        self.events.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn add(&self, events: &mut Vec<Event>, path: &[u8], flags: u32, id: u64) {
        let below = Path::new(OsStr::from_bytes(path)).strip_prefix(&self.root).ok();
        // An id of 0 is none, and that of `HistoryDone` has no meaning.
        let id = Some(id).filter(|&id| id != 0 && flags & sys::HISTORY_DONE == 0);
        for (flag, kind) in [
            (sys::IDS_WRAPPED, Kind::IdsWrapped),
            (sys::DROPPED, Kind::Rescan),
            (sys::ROOT_CHANGED, Kind::RootChanged),
            (sys::MOUNT, Kind::Mount),
            (sys::HISTORY_DONE, Kind::HistoryDone),
        ] {
            if flags & flag != 0 {
                let path = below.unwrap_or(Path::new("")).into();
                self.push(events, Event { path, id, kind });
            }
        }
        if flags == 0 || flags >= sys::ITEM {
            let (path, kind) = match below {
                Some(path) => (path.into(), Kind::Changed),
                // It has another name for our folder, so we do not know where in it this is.
                None => (PathBuf::new(), Kind::Rescan),
            };
            self.push(events, Event { path, id, kind });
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
    let mut events = shared.events();
    for ((&path, &flags), &id) in paths.iter().zip(flags).zip(ids) {
        // SAFETY: See above.
        let path = unsafe { CStr::from_ptr(path) };
        shared.add(&mut events, path.to_bytes(), flags, id);
    }
    drop(events);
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

    #[test]
    fn too_many_events_become_one_that_says_so() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/tmp/too-many");
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        let start = now();
        let stream = Stream::with_limit(&path, start, 8).unwrap();
        for number in 0..100 {
            fs::write(path.join(number.to_string()), "").unwrap();
        }
        stream.flush();
        let events = stream.wait(Duration::ZERO);
        assert!(events.len() <= 8, "{events:?}");
        assert_eq!(events[0].kind, Kind::Rescan);
        assert_eq!(events[0].path, Path::new(""));
        assert!(events[0].id.unwrap() > start);
        // It was among the first ones, and somebody can wait for it.
        assert!(events.iter().any(|event| event.kind == Kind::HistoryDone));
        fs::write(path.join("later"), "").unwrap();
        stream.flush();
        let events = stream.wait(Duration::ZERO);
        assert!(events.iter().any(|event| event.path == Path::new("later")));
    }
}
