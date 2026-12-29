//! The server and the synced folder as a device sees them.

mod check;
mod connection;
mod device;
mod folder;
mod keys;
mod plan;
mod state;

use std::{
    fmt::{self, Display, Formatter},
    io::{self, ErrorKind},
    path::PathBuf,
};

use blake3::Hash;
use engine::{Content, Op};
use protocol::{Batch, Cursor, Deleted, LIMIT, Refusal, SignedIn, Token, Version, decode, encode};
use serde::{Serialize, de::DeserializeOwned};
use ureq::Agent;

pub use check::check;
use connection::agent;
pub use device::{Device, Pace, Report};
pub use folder::{Folder, Reason};
pub use plan::Plan;
pub use state::is_running;

#[derive(Debug)]
pub enum Error {
    Refused(Refusal),
    /// There was no answer, or it was not from the server. Nobody knows whether the server did what
    /// it was asked for, but the next answer shows it. A large request can end like this too if the
    /// device is denied, because the server does not wait for the rest of it.
    Failed(io::Error),
    /// Something on this computer is not possible, for example because the disk is full.
    Disk(io::Error),
    /// The password is right, but the account has a second factor. For [`login_with_code`].
    CodeNeeded,
    /// The user wants nothing to be sent or changed now, see [`Remote::paused_by`].
    Paused,
}

impl Display for Error {
    fn fmt(&self, f: &mut Formatter) -> fmt::Result {
        match self {
            Self::Refused(Refusal::Denied) => write!(
                f,
                "this computer is signed out. Its files stay here. To sync them again, run \
                 `lagune sign-out` and then `lagune login`. Every file that is both here and on \
                 the server is there twice then"
            ),
            Self::Refused(Refusal::Full) => write!(
                f,
                "the disk of the server is almost full, so it takes nothing new. It stays here and is \
                 sent as soon as there is space again"
            ),
            Self::Refused(Refusal::WrongCode) => write!(
                f,
                "the code is wrong, or it was used before. If it is the one that your phone shows \
                 now, its clock or that of the server may be wrong. One for an emergency works anyway"
            ),
            Self::Refused(Refusal::TwoCodes) => write!(
                f,
                "there were many wrong codes with the right password, so one is not enough now. Sign \
                 in again and type two in a row, for example 123456 654321: the one that your phone \
                 shows now, and then the next one. One for an emergency works too. If the wrong ones \
                 were not yours, somebody knows your password, so change it"
            ),
            Self::Refused(refusal) => write!(f, "the server refused: {refusal:?}"),
            Self::Failed(error) => write!(f, "no valid answer from the server: {error}"),
            Self::Disk(error) => write!(f, "{error}"),
            Self::CodeNeeded => write!(
                f,
                "the account has a second factor, so a code is needed in the line after the password"
            ),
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

/// The same with a code of the second factor, or one for an emergency. An older server does not
/// understand that, but only a newer one asks for it.
pub fn login_with_code(
    url: &str,
    name: &str,
    password: &str,
    device: &str,
    code: &str,
) -> Result<(i64, Token), Error> {
    let question = (name, password, device, Some(code));
    ask(&agent(), url, "login", "", &question)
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

    /// Everything that happened after `cursor`, and the number of the device that did it. `number` is
    /// higher than that of every earlier request.
    pub fn sync(
        &self,
        number: i64,
        cursor: Cursor,
        batch: &Batch,
    ) -> Result<Vec<(i64, Op)>, Error> {
        self.ask("sync", &(number, cursor, batch))
    }

    /// The same, but changes nothing on the server, not even which request was the last one.
    pub(crate) fn look(&self, cursor: Cursor) -> Result<Vec<(i64, Op)>, Error> {
        self.sync(0, cursor, &Batch::new())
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

    /// Every device and browser of the account. An older server does not understand that.
    pub fn signed_in(&self) -> Result<Vec<SignedIn>, Error> {
        self.ask("signed-in", &())
    }

    /// Signs out this device, which has the number `device`. When this returns, its token is worth nothing.
    pub fn revoke(&self, device: i64) -> Result<(), Error> {
        self.ask("revoke", &device)
    }

    /// The same for another device or browser of the account, or for all others if it is `None`. Denied
    /// if the password is wrong.
    pub fn sign_out(&self, password: &str, device: Option<i64>) -> Result<(), Error> {
        self.ask("sign-out", &(password, device))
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
    let request = agent.post(format!("{url}/{what}"));
    let mut answer = request
        .header("Authorization", authorization)
        .send(encode(question))?;
    // From anywhere else it is not from the server.
    if what == "login" && answer.status() == 426 {
        return Err(Error::CodeNeeded);
    }
    if answer.status() != 200 {
        let hint = match answer.status().as_u16() {
            404 => ". It may be older than this program",
            429 => ", too many tries. Wait ten minutes",
            _ => "",
        };
        let message = format!("status {}{hint}", answer.status());
        return Err(io::Error::new(ErrorKind::InvalidData, message).into());
    }
    let limit = match what {
        "login" | "room" | "put" | "get" | "revoke" | "sign-out" => LIMIT as u64,
        // A list.
        _ => u64::MAX,
    };
    let body = answer.body_mut().with_config().limit(limit);
    decode::<Result<T, _>>(&body.read_to_vec()?)?.map_err(Error::Refused)
}
