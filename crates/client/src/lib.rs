//! The server and the synced folder as a device sees them.

mod check;
mod connection;
mod device;
mod folder;
mod keys;
mod plan;
mod pulse;
mod state;
mod steps;

use std::{
    fmt::{self, Display, Formatter},
    io::{self, ErrorKind, Read},
    path::PathBuf,
    time::Duration,
};

use blake3::Hash;
use engine::{Content, Op};
use protocol::{
    Batch, Cursor, Deleted, LIMIT, Piece, Refusal, SignedIn, Token, Version, decode,
    decode_entries, encode,
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use ureq::{Agent, Body, http::Response};

pub use check::check;
use connection::agent;
pub use device::{Change, Device, Pace, RECENT, Report, What};
pub use folder::{Folder, Reason};
pub use plan::Plan;
pub use pulse::watch;
pub use state::running;

/// How many bytes of a journal the device takes at once. The rest it asks for afterwards. So it needs memory
/// for the files that there are, but not for whatever a server sends.
const PIECE: u64 = 64 * 1024 * 1024;

/// How long somebody waits who has asked for something. A sync waits as long as it takes.
const PATIENCE: Duration = Duration::from_secs(30);

/// How long the list of the chunks of a file can be. That is enough for 4 TB, or for 1 TB if all of them are
/// as small as possible.
const CHUNKS: u64 = 128 * 1024 * 1024;

#[derive(Debug)]
pub enum Error {
    Refused(Refusal),
    /// There was no answer, or it was not from the server. Nobody knows whether the server did what
    /// it was asked for, but the next answer shows it. A large request can end like this too if the
    /// device is denied, because the server does not wait for the rest of it.
    Failed(io::Error),
    /// Something on this computer is not possible, for example because the disk is full.
    Disk(io::Error),
    /// Says which one, because an answer to a login is not about this computer.
    WrongPassword(&'static str),
    /// macOS keeps the token, but does not give it or take it now.
    Keychain(io::Error),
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
            Self::WrongPassword(message) => write!(f, "{message}"),
            Self::Keychain(error) => write!(
                f,
                "the token of this computer belongs in the keychain of macOS, but that says: {error}. \
                 If it is locked, `security unlock-keychain` opens it"
            ),
            Self::CodeNeeded => write!(
                f,
                "the account has a second factor, so a code is needed in the line after the password"
            ),
            Self::Paused => write!(f, "the sync is paused"),
        }
    }
}

impl Error {
    /// For programs that say it in their own words. It stays the same if the sentence changes.
    pub fn code(&self) -> &'static str {
        match self {
            Self::Refused(Refusal::Denied) => "signed_out",
            Self::Refused(Refusal::Full) => "server_full",
            Self::Refused(Refusal::Missing(_)) => "server_lost_it",
            Self::Refused(Refusal::WrongCode) => "wrong_code",
            Self::Refused(Refusal::TwoCodes) => "two_codes",
            Self::Refused(_) => "refused",
            Self::Failed(error) => match error.kind() {
                ErrorKind::InvalidInput => "not_encrypted",
                ErrorKind::QuotaExceeded => "too_many_tries",
                ErrorKind::Unsupported => "no_lagune",
                _ if has_wrong_certificate(error) => "wrong_certificate",
                _ => "no_answer",
            },
            Self::Disk(error) => match error.kind() {
                ErrorKind::StorageFull | ErrorKind::QuotaExceeded => "disk_full",
                ErrorKind::PermissionDenied | ErrorKind::ReadOnlyFilesystem => "no_access",
                ErrorKind::NotFound => "not_there",
                ErrorKind::Unsupported => "unfit_folder",
                ErrorKind::WouldBlock => "runs_already",
                ErrorKind::AlreadyExists => "name_taken",
                ErrorKind::ResourceBusy => "changes",
                ErrorKind::InvalidData => "damaged",
                // Not from the system, which says that about a name.
                ErrorKind::InvalidInput if error.raw_os_error().is_none() => "holds_state",
                _ => "other",
            },
            Self::WrongPassword(_) => "wrong_password",
            Self::Keychain(_) => "keychain",
            Self::CodeNeeded => "code_needed",
            Self::Paused => "paused",
        }
    }
}

/// Why something is not synced.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Why {
    /// For programs, see [`Error::code`].
    pub code: String,
    /// For people.
    pub text: String,
}

impl Why {
    fn new(code: &str, text: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            text: text.into(),
        }
    }
}

impl From<&Error> for Why {
    fn from(error: &Error) -> Self {
        Self::new(error.code(), error.to_string())
    }
}

impl From<io::Error> for Error {
    fn from(error: io::Error) -> Self {
        Self::Failed(error)
    }
}

impl From<ureq::Error> for Error {
    fn from(error: ureq::Error) -> Self {
        use ureq::Error::{BadUri, Protocol, Tls};
        Self::Failed(match error {
            BadUri(_) | Protocol(_) | Tls(_) => io::Error::new(ErrorKind::Unsupported, error),
            error => error.into_io(),
        })
    }
}

/// It is not for this address, not valid any more, or from nobody whom this computer trusts.
fn has_wrong_certificate(error: &io::Error) -> bool {
    let error = error.get_ref().and_then(|error| error.downcast_ref());
    matches!(error, Some(rustls::Error::InvalidCertificate(_)))
}

/// Adds the device `device` to the account `name`. The number is what the journal calls it. `url` is
/// as for [`Remote::new`].
pub fn login(url: &str, name: &str, password: &str, device: &str) -> Result<(i64, Token), Error> {
    let question = (name, password, device);
    ask(&agent(Some(PATIENCE)), url, "login", "", &question)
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
    ask(&agent(Some(PATIENCE)), url, "login", "", &question)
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
            agent: agent(None),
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

    /// Gives up if there is no answer after half a minute, because somebody waits for it.
    pub fn impatient(self) -> Self {
        let agent = agent(Some(PATIENCE));
        Self { agent, ..self }
    }

    /// Whether the server says anything at all.
    pub fn is_there(&self) -> bool {
        let request = self.agent.get(format!("{}/health", self.url));
        request.call().is_ok()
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
    let mut answer = post(agent, url, what, authorization, question)?;
    let limit = match what {
        "login" | "room" | "put" | "get" | "revoke" | "sign-out" => LIMIT as u64,
        "chunks" => CHUNKS,
        // A list that its user has asked for.
        _ => u64::MAX,
    };
    let body = answer.body_mut().with_config().limit(limit);
    let answer = decode::<Result<T, _>>(&body.read_to_vec()?);
    let answer = answer.map_err(|error| io::Error::new(ErrorKind::Unsupported, error))?;
    answer.map_err(Error::Refused)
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
        let kind = match answer.status().as_u16() {
            429 => ErrorKind::QuotaExceeded,
            // A proxy says that while the server is away.
            408 | 500.. => ErrorKind::InvalidData,
            _ => ErrorKind::Unsupported,
        };
        let message = format!("status {}{hint}", answer.status());
        return Err(io::Error::new(kind, message).into());
    }
    Ok(answer)
}
