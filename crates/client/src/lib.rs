//! The server and the synced folder as a device sees them.

mod connection;
mod device;
mod folder;
mod state;

use std::{
    fmt::{self, Display, Formatter},
    io::{self, ErrorKind},
};

use blake3::Hash;
use engine::{Content, Op};
use protocol::{Batch, LIMIT, Refusal, Token, decode, encode};
use serde::{Serialize, de::DeserializeOwned};
use ureq::Agent;

use connection::agent;
pub use device::{Device, Pace};
pub use folder::{Folder, Reason};

#[derive(Debug)]
pub enum Error {
    Refused(Refusal),
    /// There was no answer, or it was not from the server. Nobody knows whether the server did what
    /// it was asked for, but the next answer shows it. A large request can end like this too if the
    /// device is denied, because the server does not wait for the rest of it.
    Failed(io::Error),
    /// Something on this computer is not possible, for example because the disk is full.
    Disk(io::Error),
}

impl Display for Error {
    fn fmt(&self, f: &mut Formatter) -> fmt::Result {
        match self {
            Self::Refused(Refusal::Denied) => write!(
                f,
                "the server denies access: the account or the password is wrong, or this device was \
                 revoked"
            ),
            Self::Refused(refusal) => write!(f, "the server refused: {refusal:?}"),
            Self::Failed(error) => write!(f, "no valid answer from the server: {error}"),
            Self::Disk(error) => write!(f, "{error}"),
        }
    }
}

impl From<io::Error> for Error {
    fn from(error: io::Error) -> Self {
        Self::Failed(error)
    }
}

impl From<ureq::Error> for Error {
    fn from(error: ureq::Error) -> Self {
        Self::Failed(error.into_io())
    }
}

/// Adds the device `device` to the account `name`. The number is what the journal calls it. `url` is
/// as for [`Remote::new`].
pub fn login(url: &str, name: &str, password: &str, device: &str) -> Result<(i64, Token), Error> {
    ask(&agent(), url, "login", "", &(name, password, device))
}

/// The connection of a device that is logged in.
pub struct Remote {
    agent: Agent,
    url: String,
    authorization: String,
}

impl Remote {
    /// `url` is without a slash at the end. Unless the server is on this computer, it has to begin
    /// with `https`.
    pub fn new(url: &str, token: &Token) -> Self {
        Self {
            agent: agent(),
            url: url.into(),
            authorization: format!("Bearer {}", Hash::from_bytes(*token)),
        }
    }

    /// Everything that happened after entry `seen` of the journal, and the number of the device that
    /// did it. `number` is higher than that of every earlier request.
    pub fn sync(&self, number: i64, seen: i64, batch: &Batch) -> Result<Vec<(i64, Op)>, Error> {
        self.ask("sync", &(number, seen, batch))
    }

    pub fn put(&self, bytes: &[u8]) -> Result<Hash, Error> {
        verified(blake3::hash(bytes), self.ask("put", &bytes)?)
    }

    pub fn get(&self, hash: &Hash) -> Result<Vec<u8>, Error> {
        let bytes: Vec<u8> = self.ask("get", hash)?;
        verified(*hash, blake3::hash(&bytes))?;
        Ok(bytes)
    }

    /// The chunks of a content, in order. `None` if no file ever had it.
    pub fn chunks(&self, content: Content) -> Result<Option<Vec<Hash>>, Error> {
        self.ask("chunks", &content)
    }

    /// The number and the name of every device of the account.
    pub fn devices(&self) -> Result<Vec<(i64, String)>, Error> {
        self.ask("devices", &())
    }

    /// When this returns, the token of that device is worth nothing.
    pub fn revoke(&self, device: i64) -> Result<(), Error> {
        self.ask("revoke", &device)
    }

    fn ask<T: DeserializeOwned>(&self, what: &str, value: &impl Serialize) -> Result<T, Error> {
        ask(&self.agent, &self.url, what, &self.authorization, value)
    }
}

/// Something on the way may have changed the bytes.
fn verified(expected: Hash, hash: Hash) -> Result<Hash, Error> {
    if hash == expected {
        Ok(hash)
    } else {
        let message = format!("chunk {expected} was damaged on the way");
        Err(io::Error::new(ErrorKind::InvalidData, message).into())
    }
}

fn ask<T: DeserializeOwned>(
    agent: &Agent,
    url: &str,
    what: &str,
    authorization: &str,
    question: &impl Serialize,
) -> Result<T, Error> {
    let request = agent.post(format!("{url}/{what}"));
    let mut answer = request
        .header("Authorization", authorization)
        .send(encode(question))?;
    if answer.status() != 200 {
        let message = format!("status {}", answer.status());
        return Err(io::Error::new(ErrorKind::InvalidData, message).into());
    }
    let limit = match what {
        "login" | "put" | "get" | "revoke" => LIMIT as u64,
        // A list.
        _ => u64::MAX,
    };
    let body = answer.body_mut().with_config().limit(limit);
    decode::<Result<T, _>>(&body.read_to_vec()?)?.map_err(Error::Refused)
}
