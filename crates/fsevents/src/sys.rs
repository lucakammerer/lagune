//! What we use of CoreServices, CoreFoundation and libdispatch, as their headers have it.

use std::ffi::{c_char, c_void};

pub type Stream = *mut c_void;
pub type Queue = *mut c_void;
/// Any object of CoreFoundation.
pub type Object = *const c_void;

pub const NO_DEFER: u32 = 0x02;
pub const WATCH_ROOT: u32 = 0x04;
pub const FILE_EVENTS: u32 = 0x10;

/// `MustScanSubDirs`, and who dropped the events: `UserDropped` and `KernelDropped`.
pub const DROPPED: u32 = 0x01 | 0x02 | 0x04;
pub const IDS_WRAPPED: u32 = 0x08;
pub const HISTORY_DONE: u32 = 0x10;
pub const ROOT_CHANGED: u32 = 0x20;
/// `Mount` and `Unmount`.
pub const MOUNT: u32 = 0x40 | 0x80;
/// From here on the flags say what happened to a file or folder.
pub const ITEM: u32 = 0x100;

#[repr(C)]
pub struct Context {
    pub version: isize,
    pub info: *mut c_void,
    pub retain: *const c_void,
    pub release: *const c_void,
    pub copy_description: *const c_void,
}

#[repr(C)]
pub struct Uuid(pub [u8; 16]);

pub type Callback =
    unsafe extern "C" fn(Stream, *mut c_void, usize, *mut c_void, *const u32, *const u64);

#[link(name = "CoreServices", kind = "framework")]
unsafe extern "C" {
    pub fn FSEventStreamCreate(
        allocator: *const c_void,
        callback: Callback,
        context: *const Context,
        paths: Object,
        since: u64,
        latency: f64,
        flags: u32,
    ) -> Stream;
    pub fn FSEventStreamSetDispatchQueue(stream: Stream, queue: Queue);
    pub fn FSEventStreamStart(stream: Stream) -> u8;
    pub fn FSEventStreamFlushSync(stream: Stream);
    pub fn FSEventStreamStop(stream: Stream);
    pub fn FSEventStreamInvalidate(stream: Stream);
    pub fn FSEventStreamRelease(stream: Stream);
    pub fn FSEventsGetCurrentEventId() -> u64;
    pub fn FSEventsCopyUUIDForDevice(device: i32) -> Object;
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    /// Only its address is used.
    pub static kCFTypeArrayCallBacks: u8;
    pub fn CFStringCreateWithFileSystemRepresentation(
        allocator: *const c_void,
        path: *const c_char,
    ) -> Object;
    pub fn CFArrayCreate(
        allocator: *const c_void,
        values: *const Object,
        count: isize,
        callbacks: *const u8,
    ) -> Object;
    pub fn CFUUIDGetUUIDBytes(uuid: Object) -> Uuid;
    pub fn CFRelease(object: Object);
}

// In libSystem, which every program has.
unsafe extern "C" {
    pub fn dispatch_queue_create(name: *const c_char, attributes: *const c_void) -> Queue;
    pub fn dispatch_sync_f(
        queue: Queue,
        context: *mut c_void,
        work: unsafe extern "C" fn(*mut c_void),
    );
    pub fn dispatch_release(queue: Queue);
}
