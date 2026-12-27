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

/// What a device shows instead of the password: `Authorization: Bearer`, then this in hexadecimal.
pub type Token = [u8; 32];

/// What the server should do all at once, each with the chunks of its content in order.
pub type Batch = Vec<(Op, Vec<Hash>)>;

/// The device of an entry in the journal that restored something. If it had the number of the device
/// that asked for it, a running sync there would not know its own entry.
pub const RESTORED: i64 = 0;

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

/// Why the server did not do what a device asked for, or does not say what came of it.
#[derive(Debug, Serialize, Deserialize)]
pub enum Refusal {
    /// The device has to send these chunks first. They are not there, or damaged.
    Missing(Vec<Hash>),
    /// The chunks are not what the operation says.
    WrongContent,
    Op(engine::Error),
    /// The device has seen more than the journal has.
    Ahead,
    /// The name, the password or the token is wrong, or the token was revoked. If that happened during
    /// a `sync`, its batch may have been accepted just before.
    Denied,
}

pub fn encode(value: &impl Serialize) -> Vec<u8> {
    postcard::to_stdvec(value).expect("there is no limit to a vector")
}

/// Fails unless the bytes are one such value and nothing else.
pub fn decode<T: DeserializeOwned>(bytes: &[u8]) -> io::Result<T> {
    match postcard::take_from_bytes(bytes) {
        Ok((value, [])) => Ok(value),
        _ => Err(io::Error::new(ErrorKind::InvalidData, "not understood")),
    }
}
