//! The app for everybody who only wants to look at it. All see the same made-up files. Whoever changes
//! something gets a copy of their own for that, and an hour later it is gone.

use std::{
    collections::HashMap,
    fs::{self, DirBuilder, File},
    io,
    net::IpAddr,
    os::unix::fs::DirBuilderExt,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use blake3::Hash;
use engine::{Content, FileId, Kind, Op};
use protocol::{Batch, Cursor, Token};
use rusqlite::Connection;
use tokio::sync::Semaphore;

use crate::{Error, Request, Server, history::seconds, lock, random, space::Space};

/// What everybody together and each of them may do. A test can have others.
#[derive(Clone, Copy)]
pub struct Limits {
    /// Of a visit, in seconds.
    pub life: i64,
    /// Of one visitor.
    pub bytes: u64,
    pub changes: i64,
    /// Of all of them.
    pub all_bytes: u64,
    pub copies: usize,
    /// Of one address.
    pub copies_of_one: usize,
    /// In [`WHILE`].
    pub requests_of_one: u32,
    /// How long somebody may read nothing of what they have asked for. A file keeps its place until then.
    pub patience: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            life: 60 * 60,
            bytes: 20 * 1024 * 1024,
            changes: 2_000,
            all_bytes: 1024 * 1024 * 1024,
            copies: 200,
            copies_of_one: 10,
            requests_of_one: 3_000,
            patience: Duration::from_secs(60),
        }
    }
}

pub const WHILE: Duration = Duration::from_secs(10 * 60);

/// How many files are sent or received at once, for all visitors and for one address. Each needs up to
/// 4 MB of memory in one direction and 8 MB in the other.
pub const DOWNLOADS: usize = 24;
pub const UPLOADS: usize = 12;
const FILES_OF_ONE: usize = 8;

/// How long one upload may take, so that nobody keeps a place with a byte now and then.
pub const LONGEST_UPLOAD: Duration = Duration::from_secs(60);

/// So many addresses are remembered at once. Nobody else gets in then.
const MOST_ADDRESSES: usize = 100_000;

/// About what a copy needs before anything is uploaded: its folders and what belongs to the journal.
const COPY: u64 = 1_500_000;

/// An entry in the journal, with everything that belongs to it.
const ENTRY: u64 = 1024;

/// What the app says about whose files these are.
pub const ACCOUNT: &str = "demo";

/// The device that every visitor is. Those of the samples begin with 1.
const VISITOR: i64 = 1_000_000;

/// How old the samples can look at most, compared with what they should.
const VIEW: i64 = 10 * 60;

const DAY: i64 = 24 * 60 * 60;

/// How many days ago each device sent its files, the last one first, which did it just before the visit.
const DAYS: [i64; 4] = [0, 1, 6, 54];

/// Between two changes, in seconds.
const PAUSE: i64 = 7 * 60;

/// How long before the visit the last change was.
const LAST: i64 = 42 * 60;

/// The path in `demo` and the bytes of every sample, by path. See `build.rs`.
const SAMPLES: &[(&str, &[u8])] = include!(concat!(env!("OUT_DIR"), "/samples.rs"));

/// Why a visitor does not get what they ask for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Limit {
    /// They have no more space or changes.
    Full,
    /// Their hour is over.
    Over,
    /// There are too many others.
    Busy,
    /// There are too many from the same address.
    Often,
}

impl From<Limit> for Error {
    fn from(limit: Limit) -> Self {
        Self::Demo(limit)
    }
}

pub struct Demo {
    /// Everything in here is ours.
    folder: PathBuf,
    limits: Limits,
    space: Arc<Space>,
    samples: Samples,
    /// How the samples look to whoever came at some time, the oldest first.
    views: Mutex<Vec<View>>,
    copies: Mutex<HashMap<Token, Arc<Visit>>>,
    /// By all copies, in bytes.
    used: Arc<Mutex<u64>>,
    guests: Mutex<Guests>,
    /// For the name of the next folder.
    next: AtomicU64,
    /// When this began, so that no change of the clock makes a visit longer.
    began: (Instant, i64),
    /// The system releases it if the process is killed.
    _lock: File,
}

struct Samples {
    folder: PathBuf,
    /// The file of the journal.
    database: Vec<u8>,
    chunks: Vec<Hash>,
    /// The name of each device, its first entry in the journal, and how many it has.
    devices: Vec<(String, i64, i64)>,
}

struct View {
    start: i64,
    name: String,
    database: Vec<u8>,
    server: Arc<Server>,
}

struct Visit {
    address: Option<IpAddr>,
    /// `None` until it is made. Whoever needs it waits for the lock.
    server: Mutex<Option<Arc<Server>>>,
}

struct Guests {
    since: Instant,
    known: HashMap<Option<IpAddr>, Guest>,
}

struct Guest {
    requests: u32,
    files: Arc<Semaphore>,
}

impl Guests {
    fn get(&mut self, address: Option<IpAddr>) -> &mut Guest {
        self.known.entry(address).or_insert_with(|| Guest {
            requests: 0,
            files: Arc::new(Semaphore::new(FILES_OF_ONE)),
        })
    }
}

impl Demo {
    /// Deletes what an earlier process has left of its visitors. Fails if somebody has files in `folder`.
    pub fn open(folder: &Path, limits: Limits, space: Arc<Space>) -> Result<Self, Error> {
        for accounts in ["lagune", "cloud", "accounts.sqlite"] {
            let accounts = folder.join(accounts);
            if fs::symlink_metadata(&accounts).is_ok() {
                let message = format!(
                    "{} has real accounts, and everybody can reach the website. Give it another folder",
                    accounts.display()
                );
                return Err(io::Error::other(message).into());
            }
        }
        let folder = folder.join("demo-copies");
        // If it is a link, whatever it leads to is not ours.
        if !fs::symlink_metadata(&folder).is_ok_and(|it| it.is_dir()) {
            DirBuilder::new().mode(0o700).create(&folder)?;
        }
        let only_ours = File::open(&folder)?;
        only_ours.try_lock().map_err(io::Error::from)?;
        for entry in fs::read_dir(&folder)? {
            let entry = entry?;
            if entry.file_name().to_str().is_some_and(is_ours) {
                fs::remove_dir_all(entry.path())?;
            }
        }
        let demo = Self {
            samples: Samples::make(folder.join("samples"))?,
            folder,
            limits,
            space,
            views: Mutex::default(),
            copies: Mutex::default(),
            used: Arc::default(),
            guests: Mutex::new(Guests {
                since: Instant::now(),
                known: HashMap::new(),
            }),
            next: AtomicU64::new(0),
            began: (Instant::now(), seconds()),
            _lock: only_ours,
        };
        let view = demo.make_view(demo.began.1)?;
        lock(&demo.views).push(view);
        Ok(demo)
    }

    /// Since 1970.
    fn now(&self) -> i64 {
        let (instant, time) = self.began;
        time + instant.elapsed().as_secs().cast_signed()
    }

    /// A cookie for somebody new. Nothing is stored for them before they change something.
    pub(crate) fn invite(&self) -> io::Result<String> {
        let secret = Hash::from_bytes(random()?);
        let now = self.now();
        let mut views = lock(&self.views);
        if views.last().is_none_or(|view| view.start + VIEW <= now) {
            match self.make_view(now) {
                Ok(view) => views.push(view),
                // Then the samples only look a little older.
                Err(error) => eprintln!("{error:?}"),
            }
        }
        Ok(format!("{secret}.{now}"))
    }

    /// Who has this cookie. Nobody if their hour is over, or if it is from before the second of the last
    /// start. From that second they get the samples again, because nothing of theirs is left.
    ///
    /// The result is what the rest of the server takes for a token: a hash of the secret, and then when
    /// the visit began. Only this is ever stored.
    pub(crate) fn visitor(&self, cookie: &[u8]) -> Option<Token> {
        let (secret, start) = str::from_utf8(cookie).ok()?.split_once('.')?;
        let secret = Hash::from_hex(secret).ok()?;
        let start: i64 = start.parse().ok()?;
        let mut token: Token = blake3::hash(secret.as_bytes()).into();
        *token.last_chunk_mut()? = start.to_be_bytes();
        let is_possible = (self.began.1..=self.now()).contains(&start);
        (is_possible && self.check(&token).is_ok()).then_some(token)
    }

    /// Of a visit, in seconds.
    pub(crate) fn life(&self) -> i64 {
        self.limits.life
    }

    /// When the visit is over.
    pub(crate) fn until(&self, token: &Token) -> i64 {
        start(token) + self.limits.life
    }

    pub(crate) fn check(&self, token: &Token) -> Result<(), Error> {
        if self.now() < self.until(token) {
            Ok(())
        } else {
            Err(Limit::Over.into())
        }
    }

    /// Whether somebody new could not change anything.
    pub(crate) fn has_no_place(&self) -> bool {
        lock(&self.copies).len() >= self.limits.copies
            || *lock(&self.used) + COPY > self.limits.all_bytes
    }

    /// Gives the visitor files of their own, if they have none yet.
    pub(crate) fn copy(&self, token: &Token, address: Option<IpAddr>) -> Result<(), Error> {
        let visit = {
            let mut copies = lock(&self.copies);
            let there = copies.get(token).cloned();
            match there {
                Some(visit) => visit,
                None => {
                    let same = copies.values().filter(|visit| visit.address == address);
                    if same.count() >= self.limits.copies_of_one {
                        return Err(Limit::Often.into());
                    }
                    if copies.len() >= self.limits.copies {
                        return Err(Limit::Busy.into());
                    }
                    let visit = Arc::new(Visit {
                        address,
                        server: Mutex::default(),
                    });
                    copies.insert(*token, visit.clone());
                    visit
                }
            }
        };
        let mut server = lock(&visit.server);
        // Not before the lock: `sweep` may have been here, and would never come again.
        self.check(token)?;
        if server.is_none() {
            self.space.check(COPY)?;
            let quota = Quota::new(self)?;
            let database = {
                let views = lock(&self.views);
                view_at(&views, start(token))?.database.clone()
            };
            *server = Some(self.make(&name(token), &database, Some(quota))?);
        }
        Ok(())
    }

    /// The files of the visitor, or how the samples were when they came.
    pub(crate) fn enter(&self, token: &Token) -> Result<(i64, Arc<Server>), Error> {
        self.check(token)?;
        // Not locked while somebody waits for a copy that is being made.
        let visit = lock(&self.copies).get(token).cloned();
        let own = visit.and_then(|visit| lock(&visit.server).clone());
        let server = match own {
            Some(server) => server,
            None => view_at(&lock(&self.views), start(token))?.server.clone(),
        };
        Ok((VISITOR, server))
    }

    /// Number and name of everybody who has changed something.
    pub(crate) fn devices(&self) -> Vec<(i64, String)> {
        let names = self.samples.devices.iter().map(|(name, ..)| name.clone());
        (1..)
            .zip(names)
            .chain([(VISITOR, "Browser".into())])
            .collect()
    }

    /// Fails if nobody could look at the samples.
    pub(crate) fn is_ready(&self) -> Result<(), Error> {
        fs::metadata(&self.folder)?;
        let view = view_at(&lock(&self.views), self.now())?.server.clone();
        view.look().map(|_| ())
    }

    /// Counts a request. False if there were too many from this address.
    pub(crate) fn may_ask(&self, address: Option<IpAddr>) -> bool {
        let mut guests = lock(&self.guests);
        if guests.known.len() >= MOST_ADDRESSES && !guests.known.contains_key(&address) {
            return false;
        }
        let guest = guests.get(address);
        guest.requests = guest.requests.saturating_add(1);
        guest.requests <= self.limits.requests_of_one
    }

    /// The places of an address for files in both directions.
    pub(crate) fn files(&self, address: Option<IpAddr>) -> Arc<Semaphore> {
        lock(&self.guests).get(address).files.clone()
    }

    /// Deletes what nobody needs any more. Has to be called all the time.
    pub(crate) fn sweep(&self) {
        let now = self.now();
        let over: Vec<_> = {
            let mut copies = lock(&self.copies);
            copies
                .extract_if(|token, _| self.until(token) <= now)
                .collect()
        };
        for (token, visit) in over {
            if let Some(server) = lock(&visit.server).take() {
                // An upload can be at its last step.
                if let Err(error) = server.retire(VISITOR) {
                    eprintln!("{error:?}");
                }
            }
            self.discard(&name(&token));
        }
        let old: Vec<_> = {
            let mut views = lock(&self.views);
            // Whoever came before the second one began needs the first one.
            let needed = |view: &View| view.start + self.limits.life > now;
            let first = views.iter().skip(1).position(needed);
            let old = first.unwrap_or(views.len().saturating_sub(1));
            views.drain(..old).collect()
        };
        for view in old {
            self.discard(&view.name);
        }
        {
            let mut guests = lock(&self.guests);
            if guests.since.elapsed() >= WHILE {
                guests.since = Instant::now();
                guests.known.retain(|_, guest| {
                    guest.requests = 0;
                    // Somebody still has a place.
                    Arc::strong_count(&guest.files) > 1
                });
            }
        }
        if let Err(error) = self.remove_discarded() {
            eprintln!("{error:?}");
        }
    }

    /// From now on nobody can add anything to the folder, because it is not at its path any more.
    fn discard(&self, name: &str) {
        let number = self.next.fetch_add(1, Ordering::Relaxed);
        let gone = self.folder.join(format!("gone-{number}"));
        if let Err(error) = fs::rename(self.folder.join(name), gone)
            && error.kind() != io::ErrorKind::NotFound
        {
            eprintln!("{name} stays until the next start: {error}");
        }
    }

    /// If this fails, it is tried again.
    fn remove_discarded(&self) -> io::Result<()> {
        for entry in fs::read_dir(&self.folder)? {
            let entry = entry?;
            let name = entry.file_name();
            if name
                .to_str()
                .is_some_and(|it| it.starts_with("gone-") && is_ours(it))
            {
                fs::remove_dir_all(entry.path())?;
            }
        }
        Ok(())
    }

    fn make_view(&self, start: i64) -> Result<View, Error> {
        let number = self.next.fetch_add(1, Ordering::Relaxed);
        let name = format!("view-{number}");
        let database = self.samples.at(start)?;
        let server = self.make(&name, &database, None)?;
        Ok(View {
            start,
            name,
            database,
            server,
        })
    }

    /// Makes a folder with the samples.
    fn make(
        &self,
        name: &str,
        database: &[u8],
        quota: Option<Arc<Quota>>,
    ) -> Result<Arc<Server>, Error> {
        let folder = self.folder.join(name);
        let make = || -> Result<_, Error> {
            DirBuilder::new().mode(0o700).create(&folder)?;
            for chunk in &self.samples.chunks {
                let chunk = chunk.to_string();
                let start = &chunk[..2];
                fs::create_dir_all(folder.join(start))?;
                // Nobody ever changes one, so all copies can have the same.
                let [from, to] =
                    [&self.samples.folder, &folder].map(|it| it.join(start).join(&chunk));
                fs::hard_link(&from, &to).or_else(|_| fs::copy(&from, &to).map(|_| ()))?;
            }
            fs::write(folder.join("journal.sqlite"), database)?;
            let server = Server::open_with(&folder, self.space.clone(), quota)?;
            server.save_memory()?;
            Ok(Arc::new(server))
        };
        make().inspect_err(|_| self.discard(name))
    }
}

/// No name that anybody else would give to a folder.
fn is_ours(name: &str) -> bool {
    let is_number = |rest: &str| !rest.is_empty() && rest.bytes().all(|it| it.is_ascii_hexdigit());
    let starts = ["copy-", "view-", "gone-"];
    let mut rests = starts.iter().filter_map(|start| name.strip_prefix(start));
    name == "samples" || rests.any(is_number)
}

/// Of the folder of a visitor.
fn name(token: &Token) -> String {
    format!("copy-{}", Hash::from_bytes(*token))
}

/// When the visit began.
fn start(token: &Token) -> i64 {
    token
        .last_chunk()
        .map_or(0, |start| i64::from_be_bytes(*start))
}

/// The last one that began before.
fn view_at(views: &[View], start: i64) -> io::Result<&View> {
    let view = views.iter().rfind(|view| view.start <= start);
    view.ok_or_else(|| io::Error::other("there are no samples"))
}

impl Samples {
    /// Each folder in `demo` is a device with the changes that it sends, see `demo/SOURCES.md`.
    fn make(folder: PathBuf) -> Result<Self, Error> {
        DirBuilder::new().mode(0o700).create(&folder)?;
        let server = Server::open(&folder)?;
        let mut chunks = Vec::new();
        let mut ids = HashMap::new();
        let mut batches: Vec<(&str, Batch)> = Vec::new();
        for (path, bytes) in SAMPLES {
            let wrong = || io::Error::other(format!("{path} is not in the folder of a device"));
            let (device, path) = path.split_once('/').ok_or_else(wrong)?;
            if batches.last().is_none_or(|(last, _)| *last != device) {
                batches.push((device, Batch::new()));
            }
            let Some((_, batch)) = batches.last_mut() else {
                continue;
            };
            let mut parent = FileId::ROOT;
            for (end, _) in path.match_indices('/') {
                let folder = &path[..end];
                parent = match ids.get(folder) {
                    Some(id) => *id,
                    None => {
                        let op = create(parent, folder, Kind::Folder)?;
                        let id = op.id();
                        ids.insert(folder, id);
                        batch.push((op, Vec::new()));
                        id
                    }
                };
            }
            let known = ids.get(path).copied();
            // An empty one says that the device deletes it.
            if let (Some(id), true) = (known, bytes.is_empty()) {
                ids.remove(path);
                batch.push((Op::Delete { id }, Vec::new()));
                continue;
            }
            let mut own = Vec::new();
            for chunk in storage::chunks(*bytes) {
                own.push(server.store.put(&chunk?)?);
            }
            chunks.extend_from_slice(&own);
            let content = Content(blake3::hash(bytes).into());
            let op = match known {
                Some(id) => Op::Edit { id, content },
                None => create(parent, path, Kind::File(content))?,
            };
            ids.insert(path, op.id());
            batch.push((op, own));
        }
        chunks.sort_unstable_by_key(|chunk| *chunk.as_bytes());
        chunks.dedup();

        let mut devices = Vec::new();
        let mut cursor = Cursor::START;
        for (device, (name, batch)) in (1..).zip(batches) {
            // Without the number, which is only for the order.
            let name = name.split_once(' ').map_or(name, |(_, name)| name);
            devices.push((
                name.into(),
                cursor.seen + 1,
                batch.len().cast_signed() as i64,
            ));
            let entries = server.handle(&Request {
                device,
                number: 1,
                cursor,
                batch,
            })?;
            cursor = entries
                .iter()
                .fold(cursor, |cursor, entry| cursor.after(entry));
        }
        drop(server);
        let path = folder.join("journal.sqlite");
        close(Connection::open(&path)?)?;
        Ok(Self {
            database: fs::read(path)?,
            folder,
            chunks,
            devices,
        })
    }

    /// The journal as if all of it had happened before `start`. No request can say that, so this changes
    /// the file itself, which nobody has open.
    fn at(&self, start: i64) -> Result<Vec<u8>, Error> {
        let path = self.folder.join("view.sqlite");
        fs::write(&path, &self.database)?;
        let database = Connection::open(&path)?;
        let len = self.devices.len();
        for (number, (_, first, count)) in self.devices.iter().enumerate() {
            let days = DAYS.get(len - 1 - number).unwrap_or(&90);
            let begin = match days {
                0 => start - LAST - (count - 1) * PAUSE,
                // When it is day in Europe.
                days => (start.div_euclid(DAY) - days) * DAY + 8 * 60 * 60,
            };
            database.execute(
                "UPDATE journal SET time = ?1 + (entry - ?2) * ?3 WHERE entry >= ?2",
                (begin, first, PAUSE),
            )?;
        }
        close(database)?;
        Ok(fs::read(path)?)
    }
}

fn create(parent: FileId, path: &str, kind: Kind) -> io::Result<Op> {
    Ok(Op::Create {
        id: FileId(u128::from_ne_bytes(random()?)),
        parent,
        name: path.rsplit('/').next().unwrap_or(path).into(),
        kind,
    })
}

/// So that everything is in the file itself.
fn close(database: Connection) -> rusqlite::Result<()> {
    database.query_row("PRAGMA wal_checkpoint(TRUNCATE)", (), |_| Ok(()))?;
    database.close().map_err(|(_, error)| error)
}

/// What a visitor has used up. What they delete does not come back, because the versions stay.
pub struct Quota {
    limits: Limits,
    /// How many entries the samples have.
    first: i64,
    own: Mutex<u64>,
    all: Arc<Mutex<u64>>,
}

impl Quota {
    fn new(demo: &Demo) -> Result<Arc<Self>, Error> {
        let counts = demo.samples.devices.iter().map(|(.., count)| count);
        let first = counts.sum();
        let mut all = lock(&demo.used);
        if *all + COPY > demo.limits.all_bytes {
            return Err(Limit::Busy.into());
        }
        *all += COPY;
        Ok(Arc::new(Self {
            limits: demo.limits,
            first,
            own: Mutex::default(),
            all: demo.used.clone(),
        }))
    }

    /// Fails if a file of `bytes` cannot fit.
    pub(crate) fn check(&self, bytes: u64) -> Result<(), Error> {
        if lock(&self.own).saturating_add(bytes) > self.limits.bytes {
            return Err(Limit::Full.into());
        }
        Ok(())
    }

    pub(crate) fn take(&self, bytes: u64) -> Result<(), Error> {
        // Two changes at once wait for each other here.
        let mut all = lock(&self.all);
        self.check(bytes)?;
        if *all + bytes > self.limits.all_bytes {
            return Err(Limit::Busy.into());
        }
        *all += bytes;
        *lock(&self.own) += bytes;
        Ok(())
    }

    /// Before `len` entries are added to a journal that has `seen`.
    pub(crate) fn add(&self, seen: i64, len: usize) -> Result<(), Error> {
        let len = u64::try_from(len).unwrap_or(u64::MAX);
        let after = seen.saturating_add_unsigned(len);
        if after > self.first + self.limits.changes {
            return Err(Limit::Full.into());
        }
        self.take(len.saturating_mul(ENTRY))
    }
}

impl Drop for Quota {
    fn drop(&mut self) {
        *lock(&self.all) -= COPY + *lock(&self.own);
    }
}
