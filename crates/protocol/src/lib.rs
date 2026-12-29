//! What the devices and the server say to each other.
//!
//! Every request is a POST. Its body is one encoded value, and so is that of the answer, which is
//! always a `Result<_, Refusal>`.

use std::io::{self, ErrorKind};

use blake3::Hash;
use engine::Op;
use serde::{Deserialize, Serialize, de::DeserializeOwned};

/// What always has about the same size is never larger. A chunk has at most 4 MiB. Lists must not have
/// this limit: they grow with the number of files, and a list that is refused is refused for ever.
pub const LIMIT: usize = 5 * 1024 * 1024;

/// How many changes a question to `sync` may always have, and of how many bytes each has to be if there are
/// more.
const CHANGES: usize = 100_000;
const CHANGE: usize = 20;

/// What a device shows instead of the password: `Authorization: Bearer`, then this in hexadecimal.
pub type Token = [u8; 32];

/// What the server should do all at once, each with the chunks of its content in order.
pub type Batch = Vec<(Op, Vec<Hash>)>;

/// The device of an entry in the journal that restored something. If it had the number of the device
/// that asked for it, a running sync there would not know its own entry.
pub const RESTORED: i64 = 0;

/// How much of a journal somebody has seen.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Cursor {
    /// The number of entries.
    pub seen: i64,
    /// Made from all of them. A server that was restored from a backup can have as many others.
    pub check: Hash,
}

impl Cursor {
    pub const START: Self = Self {
        seen: 0,
        check: Hash::from_bytes([0; 32]),
    };

    /// `entry` is the next one, with the device that did it.
    pub fn after(&self, entry: &(i64, Op)) -> Self {
        Self {
            seen: self.seen + 1,
            check: blake3::hash(&encode(&(self.check, entry))),
        }
    }
}

/// An earlier version of a file, or the current one.
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Version {
    /// Of its entry in the journal.
    pub number: i64,
    /// Who sent it, or [`RESTORED`].
    pub device: i64,
    /// In seconds. `None` if it is older than the dates in the journal.
    pub age: Option<u64>,
    pub is_current: bool,
}

/// A file that is not there any more.
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Deleted {
    /// Where it was last, from the synced folder on. The names are separated by `/`.
    pub path: String,
    /// The [`Version::number`] of its last version.
    pub version: i64,
    /// Who deleted it.
    pub device: i64,
    /// How long ago that was, in seconds. `None` if it is older than the dates in the journal.
    pub age: Option<u64>,
}

/// A device or a browser that is signed in.
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignedIn {
    pub device: i64,
    pub name: String,
    /// How long ago it last asked for something, in seconds. `None` if it never did since this is noted.
    pub age: Option<u64>,
}

/// Why the server did not do what a device asked for, or does not say what came of it.
#[derive(Debug, Serialize, Deserialize)]
pub enum Refusal {
    /// The device has to send these chunks first. They are not there, or damaged.
    Missing(Vec<Hash>),
    /// The chunks are not what the operation says.
    WrongContent,
    Op(engine::Error),
    /// The device has seen something that the journal does not have, because the server was restored
    /// from a backup.
    Ahead,
    /// The name, the password or the token is wrong, or the token was revoked. If that happened during
    /// a `sync`, its batch may have been accepted just before.
    Denied,
    /// The disk of the server has too little space left for new files. Everything else still works.
    Full,
    /// The password is right, but not the code of the second factor. Only for a program that has sent one,
    /// because those from before do not know this.
    WrongCode,
    /// There were so many wrong codes that only two in a row count now, or one for an emergency.
    TwoCodes,
}

pub fn encode(value: &impl Serialize) -> Vec<u8> {
    postcard::to_stdvec(value).expect("there is no limit to a vector")
}

/// Entries of a journal, and whether there is nothing after them.
pub type Piece = (Vec<(i64, Op)>, bool);

/// The first entries from an answer to `sync`, of which only the first bytes may be here.
pub fn decode_entries(bytes: &[u8]) -> io::Result<Result<Piece, Refusal>> {
    let failed = || io::Error::new(ErrorKind::InvalidData, "not understood");
    let start = postcard::take_from_bytes::<Result<usize, Refusal>>(bytes);
    let (len, mut rest) = start.map_err(|_| failed())?;
    let len = match len {
        Ok(len) => len,
        Err(refusal) => return Ok(Err(refusal)),
    };
    let mut entries = Vec::new();
    while entries.len() < len {
        match postcard::take_from_bytes(rest) {
            Ok((entry, later)) => {
                entries.push(entry);
                rest = later;
            }
            Err(postcard::Error::DeserializeUnexpectedEnd) => return Ok(Ok((entries, false))),
            Err(_) => return Err(failed()),
        }
    }
    if rest.is_empty() {
        Ok(Ok((entries, true)))
    } else {
        Err(failed())
    }
}

/// Fails unless the bytes are one such value and nothing else.
pub fn decode<T: DeserializeOwned>(bytes: &[u8]) -> io::Result<T> {
    match postcard::take_from_bytes(bytes) {
        Ok((value, [])) => Ok(value),
        _ => Err(io::Error::new(ErrorKind::InvalidData, "not understood")),
    }
}

/// Whether a question to `sync` can be from a device. Each change needs 128 bytes in memory, but only 3
/// here if its id is a low number. The ids of a device are random, so even its shortest changes have 20.7
/// on average. There is no limit to how many it sends: if somebody renames a whole row of files to the name
/// of the next one, all of them have to be in one batch.
pub fn is_plausible(question: &[u8]) -> bool {
    // The batch begins with its length, which is encoded like any other number.
    match postcard::take_from_bytes::<(i64, Cursor, usize)>(question) {
        Ok(((_, _, changes), batch)) => changes <= CHANGES.max(batch.len() / CHANGE),
        Err(_) => false,
    }
}
