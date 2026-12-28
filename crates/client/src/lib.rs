//! The server and the synced folder as a device sees them.

mod connection;
mod device;
mod folder;
mod keys;
mod plan;
mod state;
mod steps;

use std::{
    fmt::{self, Display, Formatter},
    io::{self, ErrorKind, Read},
    path::PathBuf,
};

use blake3::Hash;
use engine::{Content, Op};
use protocol::{
    Batch, Cursor, Deleted, LIMIT, Refusal, Token, Version, decode, decode_entries, encode,
};
use serde::{Serialize, de::DeserializeOwned};
use ureq::{Agent, Body, http::Response};

use connection::agent;
pub use device::{Device, Pace, Report};
pub use folder::{Folder, Reason};
pub use plan::Plan;
pub use state::is_running;

/// How many bytes of a journal the device takes at once. The rest it asks for afterwards. So it needs memory
/// for the files that there are, but not for whatever a server sends.
const PIECE: u64 = 64 * 1024 * 1024;

/// How long the list of the chunks of a file can be. That is enough for 4 TB, or for 1 TB if all of them are
/// as small as possible.
const CHUNKS: u64 = 128 * 1024 * 1024;

/// Entries of a journal, and whether there is nothing after them.
pub(crate) type Piece = (Vec<(i64, Op)>, bool);

#[derive(Debug)]
pub enum Error {
    Refused(Refusal),
    /// There was no answer, or it was not from the server. Nobody knows whether the server did what
    /// it was asked for, but the next answer shows it. A large request can end like this too if the
    /// device is denied, because the server does not wait for the rest of it.
    Failed(io::Error),
    /// Something on this computer is not possible, for example because the disk is full.
    Disk(io::Error),
    /// The user wants nothing to be sent or changed now, see [`Remote::paused_by`].
    Paused,
}

impl Display for Error {
    fn fmt(&self, f: &mut Formatter) -> fmt::Result {
        match self {
            Self::Refused(Refusal::Denied) => write!(
                f,
                "the server denies access: the account or the password is wrong, or this device was \
                 revoked"
            ),
            Self::Refused(Refusal::Full) => write!(
                f,
                "the disk of the server is almost full, so it takes nothing new. It stays here and is \
                 sent as soon as there is space again"
            ),
            Self::Refused(refusal) => write!(f, "the server refused: {refusal:?}"),
            Self::Failed(error) => write!(f, "no valid answer from the server: {error}"),
            Self::Disk(error) => write!(f, "{error}"),
            Self::Paused => write!(f, "the sync is paused"),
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
#[derive(Clone)]
pub struct Remote {
    agent: Agent,
    url: String,
    authorization: String,
    pause: Option<PathBuf>,
}

impl Remote {
    /// `url` is without a slash at the end. Unless the server is on this computer, it has to begin
    /// with `https`.
    pub fn new(url: &str, token: &Token) -> Self {
        Self {
            agent: agent(),
            url: url.into(),
            authorization: format!("Bearer {}", Hash::from_bytes(*token)),
            pause: None,
        }
    }

    /// As long as there is a file `pause`, nothing is sent, and the device changes nothing in its
    /// folder. What has begun already is still finished, but not the rest of a large file.
    pub fn paused_by(self, pause: PathBuf) -> Self {
        let pause = Some(pause);
        Self { pause, ..self }
    }

    /// Fails if it is paused, also if nobody can say whether it is.
    pub(crate) fn check_pause(&self) -> Result<(), Error> {
        match self.pause.as_ref().map(|pause| pause.try_exists()) {
            None | Some(Ok(false)) => Ok(()),
            _ => Err(Error::Paused),
        }
    }

    /// What happened after `cursor`, and the number of the device that did it. If that is more than
    /// 64 MiB, only the first of it. `number` is higher than that of every earlier request.
    pub fn sync(
        &self,
        number: i64,
        cursor: Cursor,
        batch: &Batch,
    ) -> Result<Vec<(i64, Op)>, Error> {
        Ok(self.sync_piece(number, cursor, batch)?.0)
    }

    pub(crate) fn sync_piece(
        &self,
        number: i64,
        cursor: Cursor,
        batch: &Batch,
    ) -> Result<Piece, Error> {
        self.check_pause()?;
        let question = &(number, cursor, batch);
        let mut answer = post(
            &self.agent,
            &self.url,
            "sync",
            &self.authorization,
            question,
        )?;
        let body = answer.body_mut().with_config().limit(u64::MAX);
        let mut bytes = Vec::new();
        body.reader().take(PIECE).read_to_end(&mut bytes)?;
        let (entries, is_complete) = decode_entries(&bytes)?.map_err(Error::Refused)?;
        if !is_complete && (entries.is_empty() || (bytes.len() as u64) < PIECE) {
            let message = "the answer ends too early";
            return Err(io::Error::new(ErrorKind::InvalidData, message).into());
        }
        Ok((entries, is_complete))
    }

    /// The same, but changes nothing on the server, not even which request was the last one.
    pub(crate) fn look(&self, cursor: Cursor) -> Result<Piece, Error> {
        self.sync_piece(0, cursor, &Batch::new())
    }

    pub fn put(&self, bytes: &[u8]) -> Result<Hash, Error> {
        verified(blake3::hash(bytes), self.ask("put", &bytes)?)
    }

    /// Whether there is space for chunks of `len` bytes together that come now. An older server does not
    /// understand that.
    pub(crate) fn room(&self, len: u64) -> Result<(), Error> {
        self.ask("room", &len)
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

    /// Every version of what is or was at `path` in the synced folder, the newest first.
    pub fn versions(&self, path: &str) -> Result<Vec<Version>, Error> {
        self.ask("versions", &path)
    }

    /// The files that are not there any more, the one that was deleted last first.
    pub fn deleted(&self) -> Result<Vec<Deleted>, Error> {
        self.ask("deleted", &())
    }

    /// Brings one of [`Remote::versions`] back to `path` on the server. Every device gets it from there.
    pub fn restore(&self, path: &str, version: i64) -> Result<(), Error> {
        self.ask("restore", &(path, version))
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
        self.check_pause()?;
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
    let mut answer = post(agent, url, what, authorization, question)?;
    let limit = match what {
        "login" | "room" | "put" | "get" | "revoke" => LIMIT as u64,
        "chunks" => CHUNKS,
        // A list that its user has asked for.
        _ => u64::MAX,
    };
    let body = answer.body_mut().with_config().limit(limit);
    decode::<Result<T, _>>(&body.read_to_vec()?)?.map_err(Error::Refused)
}

fn post(
    agent: &Agent,
    url: &str,
    what: &str,
    authorization: &str,
    question: &impl Serialize,
) -> Result<Response<Body>, Error> {
    let request = agent.post(format!("{url}/{what}"));
    let answer = request
        .header("Authorization", authorization)
        .send(encode(question))?;
    if answer.status() != 200 {
        let message = format!("status {}", answer.status());
        return Err(io::Error::new(ErrorKind::InvalidData, message).into());
    }
    Ok(answer)
}
