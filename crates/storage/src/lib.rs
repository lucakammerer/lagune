//! Cuts files into chunks and keeps each of them once, under its BLAKE3 hash.

use std::{
    cell::Cell,
    collections::HashSet,
    fs::{self, File},
    io::{self, ErrorKind, Read, Write},
    path::{Path, PathBuf},
    rc::Rc,
    sync::atomic::{AtomicU64, Ordering},
};

use blake3::Hash;
use fastcdc::v2020::StreamCDC;

// If these change, all devices send all their files again.
const MIN_SIZE: usize = 256 * 1024;
const AVERAGE_SIZE: usize = 1024 * 1024;
const MAX_SIZE: usize = 4 * 1024 * 1024;

/// The chunks of a file, in order. Where it is cut depends only on the bytes nearby, so a change
/// leaves most chunks as they were. An empty file has none.
pub fn chunks(source: impl Read) -> impl Iterator<Item = io::Result<Vec<u8>>> {
    StreamCDC::new(source, MIN_SIZE, AVERAGE_SIZE, MAX_SIZE).map(|chunk| Ok(chunk?.data))
}

/// The same for a part of a file that begins where a chunk does. Also says of each whether the whole file
/// has it too. The last one could go on if there were more bytes, so only whoever knows that the file
/// ends there may keep it.
pub fn chunks_of_part(source: impl Read) -> impl Iterator<Item = io::Result<(Vec<u8>, bool)>> {
    let arrived = Rc::new(Cell::new(0));
    let source = Counted {
        source,
        arrived: arrived.clone(),
    };
    let mut end = 0;
    chunks(source).map(move |chunk| {
        let chunk = chunk?;
        end += chunk.len() as u64;
        let is_whole = arrived.get() > end || chunk.len() == MAX_SIZE;
        Ok((chunk, is_whole))
    })
}

struct Counted<R> {
    source: R,
    /// How many bytes were read.
    arrived: Rc<Cell<u64>>,
}

impl<R: Read> Read for Counted<R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let len = self.source.read(buffer)?;
        self.arrived.set(self.arrived.get() + len as u64);
        Ok(len)
    }
}

/// Chunks in a folder on the disk.
pub struct Store {
    folder: PathBuf,
    /// The name of the next file in [`UNFINISHED`].
    next: AtomicU64,
    /// Held as long as the store is open. The system releases it if the process is killed.
    _lock: File,
}

/// Here a chunk is written before it gets its name, so that nothing incomplete ever has one.
const UNFINISHED: &str = "unfinished";

/// What Unix says if the disk cannot read a place any more. [`ErrorKind`] has no stable name for it.
const EIO: i32 = 5;

impl Store {
    /// The folder has to exist. Fails with [`ErrorKind::WouldBlock`] if the store is open already.
    pub fn open(folder: impl Into<PathBuf>) -> io::Result<Self> {
        let folder = folder.into();
        let lock = File::create(folder.join("lock"))?;
        lock.try_lock()?;

        let unfinished = folder.join(UNFINISHED);
        match fs::remove_dir_all(&unfinished) {
            Err(error) if error.kind() != ErrorKind::NotFound => return Err(error),
            _ => fs::create_dir(unfinished)?,
        }
        for start in 0..=u8::MAX {
            fs::create_dir_all(folder.join(format!("{start:02x}")))?;
        }
        sync_folder(&folder)?;
        Ok(Self {
            folder,
            next: AtomicU64::new(0),
            _lock: lock,
        })
    }

    /// When this returns, the chunk survives a power failure. A damaged one is replaced.
    pub fn put(&self, bytes: &[u8]) -> io::Result<Hash> {
        let hash = blake3::hash(bytes);
        let (folder, name) = self.place(&hash);
        if self.get(&hash).is_err() {
            let number = self.next.fetch_add(1, Ordering::Relaxed);
            let unfinished = self.folder.join(UNFINISHED).join(number.to_string());
            let written = write(&unfinished, bytes);
            if let Err(error) = written.and_then(|()| fs::rename(&unfinished, folder.join(name))) {
                // The disk may be full. If this fails too, the next start removes it.
                let _ = fs::remove_file(unfinished);
                return Err(error);
            }
        }
        // Also if it was there already: whoever wrote it may have been killed before this.
        sync_folder(&folder)?;
        Ok(hash)
    }

    /// See [`read`].
    pub fn get(&self, hash: &Hash) -> io::Result<Vec<u8>> {
        read(&self.folder, hash)
    }

    /// Whether there is one, damaged or not.
    pub fn has(&self, hash: &Hash) -> io::Result<bool> {
        let (folder, name) = self.place(hash);
        folder.join(name).try_exists()
    }

    /// Like [`Self::get`]. When this returns, the chunk also survives a power failure: whoever wrote
    /// it may have been killed before that was so.
    pub fn secure(&self, hash: &Hash) -> io::Result<Vec<u8>> {
        let bytes = self.get(hash)?;
        sync_folder(&self.place(hash).0)?;
        Ok(bytes)
    }

    /// All chunks, also damaged ones. Those that are put meanwhile may be missing.
    pub fn list(&self) -> io::Result<HashSet<Hash>> {
        let mut chunks = HashSet::new();
        for start in 0..=u8::MAX {
            let folder = self.folder.join(format!("{start:02x}"));
            for entry in fs::read_dir(&folder)? {
                let path = entry?.path();
                let name = path.file_name().unwrap_or_default();
                // Whatever is not in the place of a chunk is not ours.
                let is_chunk = |hash: &Hash| {
                    let (folder, name) = self.place(hash);
                    folder.join(name) == path
                };
                let hash = Hash::from_hex(name.as_encoded_bytes()).ok();
                chunks.extend(hash.filter(is_chunk));
            }
        }
        Ok(chunks)
    }

    /// The caller has to know that nobody needs the chunk. It may come back after a power failure.
    pub fn remove(&self, hash: &Hash) -> io::Result<()> {
        let (folder, name) = self.place(hash);
        fs::remove_file(folder.join(name))
    }

    fn place(&self, hash: &Hash) -> (PathBuf, String) {
        place(&self.folder, hash)
    }
}

/// The folder and the name of a chunk in the store in `folder`.
fn place(folder: &Path, hash: &Hash) -> (PathBuf, String) {
    let name = hash.to_string();
    (folder.join(&name[..2]), name)
}

/// A chunk of the store in `folder`, also while another process has it open. Never returns wrong bytes:
/// fails with [`ErrorKind::InvalidData`] if the chunk is damaged and with [`ErrorKind::NotFound`] if there
/// is none.
pub fn read(folder: &Path, hash: &Hash) -> io::Result<Vec<u8>> {
    let (folder, name) = place(folder, hash);
    let damaged = || io::Error::new(ErrorKind::InvalidData, format!("chunk {hash} is damaged"));
    let bytes = fs::read(folder.join(name)).map_err(|error| match error.raw_os_error() {
        Some(EIO) => damaged(),
        _ => error,
    })?;
    if blake3::hash(&bytes) != *hash {
        return Err(damaged());
    }
    Ok(bytes)
}

fn write(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut file = File::create_new(path)?;
    file.write_all(bytes)?;
    file.sync_all()
}

/// Makes the names in a folder survive a power failure.
pub fn sync_folder(folder: &Path) -> io::Result<()> {
    File::open(folder)?.sync_all()
}
