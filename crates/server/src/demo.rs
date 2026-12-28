//! The app for everybody who only wants to look at it. All see the same made-up files. Whoever changes
//! something gets a copy of their own for that, and an hour later it is gone.

use std::{
    collections::HashMap,
    fs::{self, DirBuilder, File},
    io, iter,
    net::IpAddr,
    os::unix::fs::{DirBuilderExt, MetadataExt},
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

use crate::{
    Error, Request, Server, connection,
    history::seconds,
    lock,
    places::{Place, memory},
    random,
    sign_ins::{Network, networks},
    space::Space,
};

/// What everybody together and each of them may do. A test can have others.
#[derive(Clone, Copy)]
pub struct Limits {
    /// Of a visit, in seconds.
    pub life: i64,
    /// Of one visitor.
    pub bytes: u64,
    pub changes: u64,
    /// Of all of them. The changes are in memory too.
    pub all_bytes: u64,
    pub all_changes: u64,
    /// How much of these two is for one address. No line may take so much that others have none.
    pub percent_of_one: u64,
    pub copies: usize,
    /// Of one address.
    pub copies_of_one: usize,
    /// In `window`.
    pub requests_of_one: u32,
    pub window: Duration,
    /// How long a whole upload or a whole answer may take. Each needs memory until then, so nobody can
    /// keep it with a byte now and then.
    pub patience: Duration,
    /// How long the head of a request may take.
    pub head: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            life: 60 * 60,
            bytes: 20 * 1024 * 1024,
            changes: 2_000,
            all_bytes: 1024 * 1024 * 1024,
            all_changes: 60_000,
            percent_of_one: 10,
            copies: 200,
            copies_of_one: 10,
            requests_of_one: 3_000,
            window: Duration::from_secs(10 * 60),
            patience: Duration::from_secs(60),
            head: connection::HEAD,
        }
    }
}

const MB: usize = 1024 * 1024;

/// How much memory a file needs at most while it is sent or received: two chunks.
const FILE: usize = 8 * MB;

/// How much an upload needs at least, because it also keeps one of 512 threads.
const UPLOAD: usize = MB;

/// How long an answer that is no file can be. The list of what somebody has deleted grows with every
/// change.
pub const LONGEST_ANSWER: usize = MB;

/// In bytes, in that list.
pub const LONGEST_PATH: usize = 1024;

/// How much one visitor, one address and a network of many have. If that is memory, in bytes.
struct Shares {
    visitor: usize,
    address: usize,
    network: usize,
}

const FILES: Shares = Shares {
    visitor: 8 * MB,
    address: 12 * MB,
    network: 48 * MB,
};

const ANSWERS: Shares = Shares {
    visitor: 2 * MB,
    address: 3 * MB,
    network: 12 * MB,
};

/// How many requests may wait for something at once. Each needs a little memory too, for its head and for
/// what it asks.
const QUESTIONS: Shares = Shares {
    visitor: 64,
    address: 64,
    network: 256,
};
const ALL_QUESTIONS: usize = 1024;

/// In bytes. The longest one says where a file was.
pub const LONGEST_QUESTION: usize = 16 * 1024;

/// The same for all visitors together. The program has to do with 512 MB, and 200 copies need 130.
const ALL_FILES: usize = 96 * MB;
const ALL_ANSWERS: usize = 32 * MB;

/// For files that need more than [`UPLOAD`]. The others, as all samples, do not wait for them.
const LARGE_FILES: usize = 72 * MB;

/// So many visitors are remembered at once, and so many addresses. After that, everybody begins anew who is
/// doing nothing.
const MOST_GUESTS: usize = 10_000;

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
    used: Arc<Mutex<Total>>,
    guests: Mutex<Guests>,
    files: Arc<Semaphore>,
    large_files: Arc<Semaphore>,
    answers: Arc<Semaphore>,
    questions: Arc<Semaphore>,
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
    networks: Vec<Network>,
    /// `None` until it is made. Whoever needs it waits for the lock.
    server: Mutex<Option<Arc<Server>>>,
}

/// Whose request it is.
#[derive(Clone, Copy)]
pub struct Who {
    pub token: Token,
    /// From [`sign_ins::address`](crate::sign_ins::address). Only for the demo.
    pub address: Option<IpAddr>,
}

/// What everybody has asked for since some time ago, and what they are doing now.
#[derive(Default)]
struct Guests {
    /// Since when the requests are counted.
    since: Option<Instant>,
    /// Two tables, because anybody can make up any number of visitors. That must not touch what an address
    /// has done.
    visitors: HashMap<Key, Guest>,
    networks: HashMap<Key, Guest>,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Key {
    Visitor(Token),
    Network(Network),
}

struct Guest {
    requests: u32,
    files: Arc<Semaphore>,
    answers: Arc<Semaphore>,
    questions: Arc<Semaphore>,
}

impl Guests {
    /// `times` is as in [`networks`].
    fn get(&mut self, key: Key, times: u32) -> &mut Guest {
        let known = match key {
            Key::Visitor(_) => &mut self.visitors,
            Key::Network(_) => &mut self.networks,
        };
        if known.len() >= MOST_GUESTS && !known.contains_key(&key) {
            forget(known);
        }
        known.entry(key).or_insert_with(|| {
            let share = |shares: Shares| match key {
                Key::Visitor(_) => shares.visitor,
                Key::Network(_) if times == 1 => shares.address,
                Key::Network(_) => shares.network,
            };
            Guest {
                requests: 0,
                files: memory(share(FILES)),
                answers: memory(share(ANSWERS)),
                questions: Arc::new(Semaphore::new(share(QUESTIONS))),
            }
        })
    }

    /// Has to be called all the time.
    fn tidy(&mut self, window: Duration) {
        if self.since.get_or_insert_with(Instant::now).elapsed() >= window {
            self.since = Some(Instant::now());
            forget(&mut self.visitors);
            forget(&mut self.networks);
        }
    }
}

/// Everybody but those who still have a place.
fn forget(known: &mut HashMap<Key, Guest>) {
    known.retain(|_, guest| {
        guest.requests = 0;
        let places = [&guest.files, &guest.answers, &guest.questions];
        places.into_iter().any(|it| Arc::strong_count(it) > 1)
    });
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
            guests: Mutex::default(),
            files: memory(ALL_FILES),
            large_files: memory(LARGE_FILES),
            answers: memory(ALL_ANSWERS),
            questions: Arc::new(Semaphore::new(ALL_QUESTIONS)),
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

    /// Gives the visitor files of their own, if they have none yet.
    pub(crate) fn copy(&self, Who { token, address }: &Who) -> Result<(), Error> {
        let visit = {
            let mut copies = lock(&self.copies);
            let there = copies.get(token).cloned();
            match there {
                Some(visit) => visit,
                None => {
                    let networks = networks(*address);
                    for (network, times) in &networks {
                        let same = copies.values().filter(|it| it.networks.contains(network));
                        if same.count() >= self.limits.copies_of_one * *times as usize {
                            return Err(Limit::Often.into());
                        }
                    }
                    if copies.len() >= self.limits.copies {
                        return Err(Limit::Busy.into());
                    }
                    let visit = Arc::new(Visit {
                        networks: networks.into_iter().map(|(network, _)| network).collect(),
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
            let _reserved = self.space.reserve(COPY)?;
            let database = {
                let views = lock(&self.views);
                view_at(&views, start(token))?.database.clone()
            };
            let name = name(token);
            let folder = self.folder.join(&name);
            let quota = Quota::new(self, folder, database.len(), networks(*address))?;
            *server = Some(self.make(&name, &database, Some(quota))?);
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

    /// Counts a request, and gives it a place until its answer begins. `None` if there were too many from
    /// this address or from those around it, or if too many wait. What is refused to one address does not
    /// count for the others.
    pub(crate) fn may_ask(&self, address: Option<IpAddr>) -> Option<Place> {
        let mut from = Vec::new();
        {
            let mut guests = lock(&self.guests);
            for (network, times) in networks(address) {
                let guest = guests.get(Key::Network(network), times);
                guest.requests = guest.requests.saturating_add(1);
                if guest.requests > self.limits.requests_of_one.saturating_mul(times) {
                    return None;
                }
                from.push(guest.questions.clone());
            }
        }
        Place::take_now(from.into_iter().chain([self.questions.clone()]))
    }

    /// Memory for a file of `len` bytes that is sent.
    pub(crate) async fn place_for_download(&self, who: &Who, len: u64) -> Option<Place> {
        let len = usize::try_from(len).map_or(FILE, |len| len.min(FILE));
        self.place_for_file(who, len).await
    }

    /// The same for one that is received. Each byte is in memory twice, as part of a chunk and before.
    pub(crate) async fn place_for_upload(&self, who: &Who, len: Option<u64>) -> Option<Place> {
        let len = len.and_then(|len| usize::try_from(len).ok()?.checked_mul(2));
        self.place_for_file(who, len.unwrap_or(FILE).clamp(UPLOAD, FILE))
            .await
    }

    async fn place_for_file(&self, who: &Who, len: usize) -> Option<Place> {
        let own = self.shares(who, |guest| &guest.files);
        let large = (len > UPLOAD).then(|| self.large_files.clone());
        let all = own.into_iter().chain(large).chain([self.files.clone()]);
        Place::memory(all, len, self.patience()).await
    }

    /// Memory for an answer that is no file, as long as it can be.
    pub(crate) async fn place_for_answer(&self, who: &Who) -> Option<Place> {
        let own = self.shares(who, |guest| &guest.answers);
        let all = own.into_iter().chain([self.answers.clone()]);
        Place::memory(all, LONGEST_ANSWER, self.patience()).await
    }

    /// When an upload that begins now has to be done.
    pub(crate) fn end_of_upload(&self) -> Instant {
        Instant::now() + self.limits.patience
    }

    /// So long that all have ended by then who had a place before.
    fn patience(&self) -> Duration {
        self.limits.patience + Duration::from_secs(5)
    }

    /// What `of` says for the visitor, the address and the networks around it, in this order.
    fn shares(&self, who: &Who, of: fn(&Guest) -> &Arc<Semaphore>) -> Vec<Arc<Semaphore>> {
        let networks = networks(who.address).into_iter();
        let networks = networks.map(|(network, times)| (Key::Network(network), times));
        let mut guests = lock(&self.guests);
        iter::once((Key::Visitor(who.token), 1))
            .chain(networks)
            .map(|(key, times)| of(guests.get(key, times)).clone())
            .collect()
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
        lock(&self.guests).tidy(self.limits.window);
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

/// What somebody has used up.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct Used {
    /// On the disk.
    bytes: u64,
    changes: u64,
}

impl Used {
    /// Whether there is still so much `more` in `percent` of what all visitors may have.
    fn has(self, more: Self, limits: &Limits, percent: u64) -> bool {
        let fits = |used: u64, more, all: u64| {
            used.saturating_add(more) <= all.saturating_mul(percent) / 100
        };
        fits(self.bytes, more.bytes, limits.all_bytes)
            && fits(self.changes, more.changes, limits.all_changes)
    }

    fn replace(&mut self, before: Self, after: Self) {
        self.bytes = self.bytes - before.bytes + after.bytes;
        self.changes = self.changes - before.changes + after.changes;
    }
}

/// What the visitors who are there now have used up together.
#[derive(Default)]
struct Total {
    all: Used,
    networks: HashMap<Network, Used>,
}

impl Total {
    /// Fails if somebody in `networks` cannot have so much `more`. Those around an address have two and four
    /// times as much as itself. As many times as for copies would be more than there is.
    fn check(&self, networks: &[(Network, u32)], more: Used, limits: &Limits) -> Result<(), Error> {
        for (network, times) in networks {
            let used = self.networks.get(network).copied().unwrap_or_default();
            let percent = limits.percent_of_one * u64::from(times.isqrt());
            if !used.has(more, limits, percent) {
                return Err(Limit::Often.into());
            }
        }
        if !self.all.has(more, limits, 100) {
            return Err(Limit::Busy.into());
        }
        Ok(())
    }

    fn replace(&mut self, networks: &[(Network, u32)], before: Used, after: Used) {
        self.all.replace(before, after);
        for (network, _) in networks {
            let used = self.networks.entry(*network).or_default();
            used.replace(before, after);
            if *used == Used::default() {
                self.networks.remove(network);
            }
        }
    }
}

/// What a visitor has used up. What they delete does not come back, because the versions stay.
pub struct Quota {
    limits: Limits,
    /// Of the copy.
    folder: PathBuf,
    /// How long the file of the journal was at first.
    len: u64,
    /// How many entries the samples have.
    first: i64,
    /// Where the visitor comes from.
    networks: Vec<(Network, u32)>,
    own: Mutex<Own>,
    all: Arc<Mutex<Total>>,
}

#[derive(Default)]
struct Own {
    chunks: u64,
    /// By how much its files have grown. That is more than what is in it, above all if somebody reads
    /// while it is written.
    journal: u64,
    changes: u64,
}

impl Own {
    fn used(&self) -> Used {
        Used {
            bytes: COPY + self.chunks + self.journal,
            changes: self.changes,
        }
    }
}

impl Quota {
    fn new(
        demo: &Demo,
        folder: PathBuf,
        len: usize,
        networks: Vec<(Network, u32)>,
    ) -> Result<Arc<Self>, Error> {
        let counts = demo.samples.devices.iter().map(|(.., count)| count);
        let first = counts.sum();
        let own = Own::default();
        let mut all = lock(&demo.used);
        all.check(&networks, own.used(), &demo.limits)?;
        all.replace(&networks, Used::default(), own.used());
        Ok(Arc::new(Self {
            limits: demo.limits,
            folder,
            len: u64::try_from(len).unwrap_or(u64::MAX),
            first,
            networks,
            own: Mutex::new(own),
            all: demo.used.clone(),
        }))
    }

    /// Fails if a file of `bytes` cannot fit.
    pub(crate) fn check(&self, bytes: u64) -> Result<(), Error> {
        self.check_in(&lock(&self.all), self.limits.bytes, bytes, 0)
    }

    /// Fails if there is not so much more in `limit`, which is for the bytes of this visitor, in what all may
    /// have, or in the part of it for where they come from.
    fn check_in(&self, all: &Total, limit: u64, bytes: u64, changes: u64) -> Result<(), Error> {
        let own = lock(&self.own);
        let after = (own.chunks + own.journal).saturating_add(bytes);
        if after > limit {
            return Err(Limit::Full.into());
        }
        all.check(&self.networks, Used { bytes, changes }, &self.limits)
    }

    /// For a chunk.
    pub(crate) fn take(&self, bytes: u64) -> Result<(), Error> {
        // Two changes at once wait for each other here.
        let mut all = lock(&self.all);
        self.check_in(&all, self.limits.bytes, bytes, 0)?;
        self.count(&mut all, |own| own.chunks += bytes);
        Ok(())
    }

    /// After [`Self::take`], if the chunk is not there any more.
    pub(crate) fn give_back(&self, bytes: u64) {
        self.count(&mut lock(&self.all), |own| own.chunks -= bytes);
    }

    fn count(&self, all: &mut Total, change: impl FnOnce(&mut Own)) {
        let mut own = lock(&self.own);
        let before = own.used();
        change(&mut own);
        all.replace(&self.networks, before, own.used());
    }

    /// What `len` more entries need in a journal that has `seen`, until [`Self::measure`] knows it. To undo a
    /// deletion, a visitor has as many again, which is enough for everything that they can have deleted.
    pub(crate) fn take_entries(&self, seen: i64, len: usize, is_undo: bool) -> Result<(), Error> {
        let changes = u64::try_from(len).unwrap_or(u64::MAX);
        let more = if is_undo { self.limits.changes } else { 0 };
        let after = self.changes(seen).saturating_add(changes);
        if after > self.limits.changes + more {
            return Err(Limit::Full.into());
        }
        let (limit, bytes) = (
            self.limits.bytes + more * ENTRY,
            changes.saturating_mul(ENTRY),
        );
        // Others from the same address can be here at the same time.
        let mut all = lock(&self.all);
        self.check_in(&all, limit, bytes, changes)?;
        self.count(&mut all, |own| {
            own.journal += bytes;
            own.changes += changes;
        });
        Ok(())
    }

    /// How many of the `entries` in the journal are not from the samples.
    fn changes(&self, entries: i64) -> u64 {
        u64::try_from(entries - self.first).unwrap_or(0)
    }

    /// Counts what the journal really needs, now that it has `entries`.
    pub(crate) fn measure(&self, entries: i64) {
        let names = ["journal.sqlite", "journal.sqlite-wal", "journal.sqlite-shm"];
        let files = names.map(|name| fs::metadata(self.folder.join(name)));
        // The visit is over, and what is left of it has another name.
        if files[0].is_err() {
            return;
        }
        let bytes: u64 = files.iter().flatten().map(|file| file.blocks() * 512).sum();
        self.count(&mut lock(&self.all), |own| {
            own.journal = bytes.saturating_sub(self.len);
            own.changes = self.changes(entries);
        });
    }
}

impl Drop for Quota {
    fn drop(&mut self) {
        let used = lock(&self.own).used();
        lock(&self.all).replace(&self.networks, used, Used::default());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Whoever has a /32 has more addresses than there is memory. Nobody else may notice that.
    #[test]
    fn many_addresses_shut_nobody_out() {
        let mut guests = Guests::default();
        let key = |number: usize| {
            let address = u32::try_from(number).unwrap();
            Key::Network((Some(IpAddr::V4(address.into())), 32))
        };
        let used = guests.get(key(0), 1).files.clone();
        let place = used.clone().try_acquire_owned().unwrap();
        drop(used);
        let left = guests.get(key(0), 1).files.available_permits();
        for number in 1..=3 * MOST_GUESTS {
            let guest = guests.get(key(number), 1);
            assert_eq!(guest.requests, 0);
            guest.requests += 1;
            assert!(guests.networks.len() <= MOST_GUESTS);
        }
        // A place that somebody has does not come back like this.
        assert_eq!(guests.get(key(0), 1).files.available_permits(), left);
        drop(place);
        guests.tidy(Duration::ZERO);
        assert!(guests.networks.is_empty());
    }

    #[test]
    fn made_up_visitors_do_not_reset_what_an_address_has_done() {
        let mut guests = Guests::default();
        let address = Key::Network((Some(IpAddr::from([203, 0, 113, 7])), 32));
        guests.get(address, 1).requests = 7;
        for number in 0..=MOST_GUESTS {
            let mut token = Token::default();
            token[..8].copy_from_slice(&number.to_be_bytes());
            guests.get(Key::Visitor(token), 1);
            assert!(guests.visitors.len() <= MOST_GUESTS);
        }
        assert_eq!(guests.get(address, 1).requests, 7);
    }
}
