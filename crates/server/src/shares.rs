//! Links to one file or one folder, for people without an account. Whoever has one can look and download,
//! and nothing else.
//!
//! The secret of a link is behind the `#` of its address, which no browser sends. The page of the link
//! sends it in the body of a request and gets a cookie for it, which counts only below the address of this
//! link. So there is no secret in any address, and two links or a link and an account know nothing of each
//! other.

use std::{
    collections::{BTreeMap, HashMap},
    io::{self, Write},
    net::IpAddr,
    sync::{Arc, Mutex},
    time::Instant,
};

use axum::{
    Json, Router,
    body::Body,
    extract::{DefaultBodyLimit, Path, Request, State},
    http::{HeaderMap, Method, StatusCode, Version, header},
    middleware::{Next, from_fn, map_response},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use blake3::Hash;
use engine::{FileId, Kind, Tree};
use protocol::{Refusal, Token};
use rusqlite::{Connection, OptionalExtension, Row, TransactionBehavior};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use tokio::sync::Semaphore;

use crate::{
    Accounts, Error, SHORTEST_PASSWORD, Server,
    accounts::{self, key},
    connection,
    history::{self, seconds},
    lock,
    network::{PATIENCE, SMALL, Shared, aside, read_login, turn_to_hash, with_files},
    places::{Place, UNIT, within},
    random,
    sign_ins::{self, Network, Tried, WHILE, networks, too_often},
    web::{self, Ask, Entry, Failure, Session, not_found, why},
};

/// How long a link can last, in days.
const LONGEST: i64 = 365;

/// How many links one account can have at once.
const MOST: i64 = 100;

/// How many requests are answered at once to one address, for one link and to all visitors together. Lists
/// and files count apart. Each keeps its place until its last byte is sent. None of them needs a place that
/// an account has. If two links have all that they can, there is as much left for a third one.
const OF_ADDRESS: u32 = 4;
const OF_LINK: usize = 5;
const OF_ALL: usize = 16;

/// How much memory the lists that are longer than [`SMALL`] have for one link and for all together, in
/// bytes. One that needs more than a link has gets all of that.
const LISTS_OF_LINK: usize = 32 * 1024 * 1024;
const LISTS: usize = 3 * LISTS_OF_LINK;

/// How many passwords of links are in the line for [`turn_to_hash`] at once, so that there is always room
/// for whoever signs in.
const IN_LINE: usize = 5;

/// How many wrong passwords there can be for one link in [`WHILE`], from wherever they come.
const GUESSES: u32 = 100;

/// Beside those of the accounts. An older server does not mind it.
pub const TABLE: &str = "
    CREATE TABLE IF NOT EXISTS shares (
        -- Random, and a part of the address. Everybody may know it.
        share INTEGER PRIMARY KEY,
        account TEXT NOT NULL REFERENCES accounts ON DELETE CASCADE,
        -- Only the hash of both, as for a device.
        token BLOB NOT NULL,
        pass BLOB NOT NULL,
        -- The id of the file or folder, wherever it is.
        item BLOB NOT NULL,
        -- How many entries the journal had when somebody asked for the link.
        seen INTEGER NOT NULL,
        password TEXT,
        -- In seconds since 1970.
        ends INTEGER NOT NULL
    ) STRICT;
";

pub fn routes() -> Router<Arc<Accounts>> {
    let small = || DefaultBodyLimit::max(SMALL);
    Router::new()
        .route("/web/shares", get(list))
        .route("/web/share", post(make).layer(small()))
        .route("/web/share/end", post(end).layer(small()))
        .route("/share/{link}/open", post(open))
        .route("/share/{link}/password", post(unlock))
        .route("/share/{link}/folder/{id}", get(folder))
        .route("/share/{link}/file/{id}", get(file))
        .layer(from_fn(web::only_for_the_app))
        // The same for every link, also for one that never was.
        .route("/share/{link}/", get(page))
        .layer(map_response(web::hide_from_search))
}

const PAGE: &str = include_str!("../../../web/share.html");

async fn page() -> Response {
    let headers = [
        (header::CONTENT_TYPE, "text/html".into()),
        (header::CONTENT_SECURITY_POLICY, web::app_policy(false)),
    ];
    (headers, web::with_name(PAGE)).into_response()
}

/// Passwords of links, with a limit of their own: whoever guesses here can still sign in, and the other way
/// round.
static PASSWORDS: Mutex<Tried> = Mutex::new(Tried::with(10));

/// Links that are none. Nobody can guess one, but nobody should keep the server busy with it either. Those
/// that are right do not count, because many visitors can have one address.
static LINKS: Mutex<Tried> = Mutex::new(Tried::with(100));

/// [`sign_ins::limit`] for links.
pub async fn limit(request: Request, next: Next) -> Response {
    let path = request.uri().path();
    let is_try = path.starts_with("/share/") && request.method() == Method::POST;
    if !is_try || !web::is_from_the_app(request.headers()) {
        return next.run(request).await;
    }
    let is_password = path.ends_with("/password");
    let tried = if is_password { &PASSWORDS } else { &LINKS };
    let (address, now) = (sign_ins::address(request.headers()), Instant::now());
    if !lock(tried).may_try(address, now) {
        return too_often();
    }
    let response = next.run(request).await;
    let counts = match is_password {
        // Those that are right do not count either, for the same reason as links that work.
        true => !matches!(
            response.status(),
            StatusCode::OK | StatusCode::SERVICE_UNAVAILABLE
        ),
        false => response.status() == StatusCode::UNAUTHORIZED,
    };
    if !counts {
        lock(tried).give_back(address, now);
    }
    response
}

/// For each link when its current [`WHILE`] began, and how many wrong passwords there were since.
static WRONG: Mutex<BTreeMap<i64, (Instant, u32)>> = Mutex::new(BTreeMap::new());

/// Notes one more if it `was_wrong`. True if there were too many.
fn guess(link: i64, was_wrong: bool) -> bool {
    let mut wrong = lock(&WRONG);
    wrong.retain(|_, (start, _)| start.elapsed() < WHILE);
    if was_wrong {
        wrong.entry(link).or_insert((Instant::now(), 0)).1 += 1;
    }
    wrong.get(&link).is_some_and(|(_, count)| *count >= GUESSES)
}

/// What of the server is for visitors.
pub struct Places {
    lists: Few,
    files: Few,
    /// See [`LISTS`].
    memory: Few,
    /// See [`IN_LINE`]. One for each link, so whoever guesses at one keeps nobody from the others.
    passwords: Few,
}

impl Default for Places {
    fn default() -> Self {
        Self {
            lists: Few::new(OF_LINK, OF_ALL),
            files: Few::new(OF_LINK, OF_ALL),
            memory: Few::new(LISTS_OF_LINK / UNIT, LISTS / UNIT),
            passwords: Few::new(1, IN_LINE),
        }
    }
}

/// What there is of something for each link, and for all together.
struct Few {
    /// Only for those who are here now.
    own: Mutex<HashMap<Key, Arc<Semaphore>>>,
    of_link: usize,
    all: Arc<Semaphore>,
}

#[derive(PartialEq, Eq, Hash)]
enum Key {
    Link(i64),
    Network(Network),
}

impl Few {
    fn new(of_link: usize, all: usize) -> Self {
        Self {
            own: Mutex::default(),
            of_link,
            all: Arc::new(Semaphore::new(all)),
        }
    }

    /// Only for whoever has a link, or strangers could make visitors wait.
    async fn place(&self, accounts: &Arc<Accounts>, visitor: Visitor) -> Result<Place, Error> {
        let same = accounts.clone();
        aside(move || same.visit(&visitor)).await?;
        connection::know(holder(visitor.link), 0);
        let networks = networks(visitor.address).into_iter();
        let places = self.of(
            networks.map(|(network, times)| (network, (OF_ADDRESS * times) as usize)),
            visitor.link,
        );
        if let Some(place) = Place::take_now(places.clone()) {
            return Ok(place.staying());
        }
        // Whoever reads nothing never hears that a link is over by now, and would keep the place.
        let (links, accounts) = (self.links(), accounts.clone());
        for link in aside(move || accounts.over(links)).await? {
            connection::end(&holder(link));
        }
        let place = Place::take(places, 1, PATIENCE).await;
        Ok(place.ok_or(Error::Busy)?.staying())
    }

    /// What `link` and these networks have, each with how much that is. In this order for the same reason as
    /// in `wait_for_place`.
    fn of(
        &self,
        networks: impl IntoIterator<Item = (Network, usize)>,
        link: i64,
    ) -> Vec<Arc<Semaphore>> {
        let mut own = lock(&self.own);
        // Whoever has a place or waits for one has a copy.
        own.retain(|_, places| Arc::strong_count(places) > 1);
        let networks = networks.into_iter();
        let networks = networks.map(|(network, most)| (Key::Network(network), most));
        let mut places = Vec::new();
        for (key, most) in networks.chain([(Key::Link(link), self.of_link)]) {
            let own = own.entry(key);
            let own = own.or_insert_with(|| Arc::new(Semaphore::new(most)));
            places.push(own.clone());
        }
        places.push(self.all.clone());
        places
    }

    /// Those that have a place or wait for one.
    fn links(&self) -> Vec<i64> {
        let own = lock(&self.own);
        let links = own.keys().filter_map(|key| match key {
            Key::Link(link) => Some(*link),
            Key::Network(_) => None,
        });
        links.collect()
    }
}

/// All visitors of a link count as one account for the limit of connections.
fn holder(link: i64) -> String {
    format!("link {}", write_link(link))
}

/// Somebody with a cookie for a link. Nobody has looked at it yet.
#[derive(Clone, Copy)]
struct Visitor {
    link: i64,
    pass: Hash,
    address: Option<IpAddr>,
}

/// The names of that cookie, for the same reason as those of a session. Each link has its own, because they
/// have different paths.
const PASS: &[&str; 2] = &["lagune-link", "__Secure-lagune-link"];

impl Visitor {
    fn new(link: &str, headers: &HeaderMap) -> Result<Self, Error> {
        Ok(Self {
            link: parse_link(link)?,
            pass: read_pass(headers).ok_or(Refusal::Denied)?,
            address: sign_ins::address(headers),
        })
    }
}

fn read_pass(headers: &HeaderMap) -> Option<Hash> {
    web::read_cookies(headers, PASS).find_map(|it| Hash::from_hex(it).ok())
}

/// What the cookie for a link has to be. It is worth nothing after the link has another password, and
/// neither the token alone nor the database is enough to make it.
fn make_pass(token: &Token, password: Option<&str>) -> Hash {
    blake3::keyed_hash(token, password.unwrap_or_default().as_bytes())
}

fn write_link(link: i64) -> String {
    format!("{:016x}", link.cast_unsigned())
}

/// Whatever is no link looks like one that is over.
fn parse_link(link: &str) -> Result<i64, Error> {
    let link = u64::from_str_radix(link, 16);
    Ok(link.map_err(|_| Refusal::Denied)?.cast_signed())
}

/// What the page of a link says to get in.
#[derive(Deserialize)]
struct Open {
    token: String,
}

/// The same for a link with a password. At an address of its own, because each one is a try.
#[derive(Deserialize)]
struct Unlock {
    token: String,
    password: String,
}

/// From anybody.
async fn read<T: DeserializeOwned>(request: Request) -> Result<T, Response> {
    let (parts, body) = request.into_parts();
    let body = Body::from(read_login(body).await?);
    web::json(Request::from_parts(parts, body)).await
}

async fn open(
    State(accounts): Shared,
    Path(link): Path<String>,
    headers: HeaderMap,
    request: Request,
) -> Result<Response, Failure> {
    let Open { token } = match read(request).await {
        Ok(open) => open,
        Err(wrong) => return Ok(wrong),
    };
    let link = parse_link(&link)?;
    let (password, pass) = find(&accounts, link, token).await?;
    if password.is_some() && read_pass(&headers) != Some(pass) {
        return Ok(why(StatusCode::FORBIDDEN, "password"));
    }
    let_in(accounts, link, pass, &headers).await
}

async fn unlock(
    State(accounts): Shared,
    Path(link): Path<String>,
    headers: HeaderMap,
    request: Request,
) -> Result<Response, Failure> {
    let Unlock { token, password } = match read(request).await {
        Ok(unlock) => unlock,
        Err(wrong) => return Ok(wrong),
    };
    let link = parse_link(&link)?;
    let (stored, pass) = find(&accounts, link, token).await?;
    if let Some(stored) = stored {
        let line = accounts.visits.passwords.of([], link);
        let in_line = Place::take(line, 1, PATIENCE).await.ok_or(Error::Busy)?;
        if guess(link, false) {
            return Ok(too_often());
        }
        let turn = turn_to_hash().await?;
        let is_right = aside(move || {
            let _turn = (turn, in_line);
            Ok(accounts::is_right(&password, &stored)?)
        });
        if !is_right.await? {
            guess(link, true);
            return Ok(why(StatusCode::FORBIDDEN, "password"));
        }
    }
    let_in(accounts, link, pass, &headers).await
}

/// What is stored of its password, and what the cookie for it has to be.
async fn find(
    accounts: &Arc<Accounts>,
    link: i64,
    token: String,
) -> Result<(Option<String>, Hash), Error> {
    let token: Token = Hash::from_hex(token).map_err(|_| Refusal::Denied)?.into();
    let accounts = accounts.clone();
    aside(move || {
        let password = accounts.password_of_link(link, &token)?;
        let pass = make_pass(&token, password.as_deref());
        Ok((password, pass))
    })
    .await
}

/// Gives the cookie to whoever knows the secret, and says what the link is for.
async fn let_in(
    accounts: Arc<Accounts>,
    link: i64,
    pass: Hash,
    headers: &HeaderMap,
) -> Result<Response, Failure> {
    let address = sign_ins::address(headers);
    let visitor = Visitor {
        link,
        pass,
        address,
    };
    let _place = accounts.visits.lists.place(&accounts, visitor).await?;
    let item = look(accounts.clone(), visitor, None, |it| it.entry(it.way[0])).await?;
    let is_plain = web::is_here(headers) && web::is_own_origin(headers);
    let [name, rules] = web::cookie_rules(PASS, is_plain);
    let path = format!("/share/{}/", write_link(link));
    let cookie = format!("{name}={pass}; Path={path}; {rules}; {}", web::SESSION_SITE);
    Ok(([(header::SET_COOKIE, cookie)], Json(item)).into_response())
}

/// What a visitor may see of the files of an account.
struct View<'a> {
    server: &'a Server,
    tree: &'a Tree,
    /// How many entries the journal had then.
    seen: i64,
    /// From what they want up to what the link is for, with both.
    way: Vec<FileId>,
}

impl View<'_> {
    fn entry(&self, id: FileId) -> Result<Entry, Error> {
        let node = self.tree.get(id).ok_or_else(not_found)?;
        Entry::new(&lock(&self.server.details), self.seen, id, node)
    }
}

/// The only way to a file for a visitor. `id` is what they want, or `None` for what the link is for.
///
/// Every time anew: the link may have ended, and somebody may have moved the file out of the folder or
/// something else into it. What the link is for and what is wanted are both from the same moment.
async fn look<T: Send + 'static>(
    accounts: Arc<Accounts>,
    visitor: Visitor,
    id: Option<FileId>,
    work: impl FnOnce(&View) -> Result<T, Error> + Send + 'static,
) -> Result<T, Error> {
    aside(move || {
        let (account, item, since) = accounts.visit(&visitor)?;
        let server = accounts.server(account)?;
        let (tree, end) = server.look()?;
        // Then the link is worth as much as one that has ended.
        if is_gone(&server, &tree, end.seen, item, since)? {
            return Err(Refusal::Denied.into());
        }
        let view = View {
            server: &server,
            tree: &tree,
            seen: end.seen,
            way: way(&tree, id.unwrap_or(item), item).ok_or_else(not_found)?,
        };
        let result = work(&view);
        // As in `with_place`: the disk can hang, and the link can end meanwhile.
        accounts.visit(&visitor)?;
        result
    })
    .await
}

/// Whether `item` was deleted at any time after the journal had `since` entries. It can be there all the
/// same: a device that was away and has changed it brings it back with its id. Nobody wanted to share that.
fn is_gone(
    server: &Server,
    tree: &Tree,
    seen: i64,
    item: FileId,
    since: i64,
) -> Result<bool, Error> {
    if tree.get(item).is_none() {
        return Ok(true);
    }
    let details = lock(&server.details);
    let mut deletion = details.prepare_cached(
        "SELECT 1 FROM journal WHERE id = ?1 AND op = 'delete' AND entry > ?2 AND entry <= ?3",
    )?;
    Ok(deletion.exists((item.0.to_be_bytes(), since, seen))?)
}

/// From `id` up to `item`, with both. `None` if `id` is not there, or not `item` and not below it.
fn way(tree: &Tree, id: FileId, item: FileId) -> Option<Vec<FileId>> {
    let mut way = Vec::new();
    let mut here = id;
    loop {
        // The root is not in the tree, so this ends there.
        let node = tree.get(here)?;
        way.push(here);
        if here == item {
            return Some(way);
        }
        here = node.parent;
    }
}

#[derive(Serialize)]
struct Folder {
    /// From what the link is for to this one. Whatever is above it is nobody's business.
    path: Vec<Entry>,
    entries: Vec<Entry>,
}

/// About what it takes to make the list, in bytes. Each name is there twice for a moment.
fn size_of_list(view: &View) -> usize {
    let inside = view.tree.children(view.way[0]).map(|(_, node)| node);
    let above = view.way.iter().filter_map(|id| view.tree.get(*id));
    let nodes = inside.chain(above);
    nodes.map(|node| 2 * node.name.len() + 500).sum()
}

async fn folder(
    State(accounts): Shared,
    Path((link, id)): Path<(String, String)>,
    headers: HeaderMap,
) -> Result<Response, Failure> {
    let visitor = Visitor::new(&link, &headers)?;
    let mut place = accounts.visits.lists.place(&accounts, visitor).await?;
    let id = web::parse(&id)?;
    let size = look(accounts.clone(), visitor, Some(id), |it| {
        Ok(size_of_list(it))
    });
    let size = size.await?;
    let mut memory = None;
    if size > SMALL {
        // Before there is a list, or everybody who waits would have one.
        let of_link = accounts.visits.memory.of([], visitor.link);
        let taken = Place::memory(of_link, size.min(LISTS_OF_LINK), PATIENCE).await;
        memory = Some(taken.ok_or(Error::Busy)?);
    }
    let list = look(accounts.clone(), visitor, Some(id), |it| {
        let id = it.way[0];
        if it.tree.get(id).is_none_or(|node| node.kind != Kind::Folder) {
            return Err(not_found());
        }
        let path = it.way.iter().rev().map(|id| it.entry(*id));
        let folder = Folder {
            path: path.collect::<Result<_, _>>()?,
            entries: web::entries_of(it.server, it.seen, it.tree, id)?,
        };
        web::write_json(&folder, false)
    });
    let list = list.await?;
    if let Some(mut memory) = memory {
        memory.shrink(list.len());
        place = place.and(memory);
    }
    let kind = [(header::CONTENT_TYPE, "application/json")];
    Ok((kind, within(&Arc::new(place), list)).into_response())
}

/// Always the current version.
async fn file(
    State(accounts): Shared,
    protocol: Version,
    Path((link, id)): Path<(String, String)>,
    headers: HeaderMap,
) -> Result<Response, Failure> {
    // For the same reason as in the app.
    if protocol < Version::HTTP_11 {
        return Ok(StatusCode::HTTP_VERSION_NOT_SUPPORTED.into_response());
    }
    let visitor = Visitor::new(&link, &headers)?;
    let place = accounts.visits.files.place(&accounts, visitor).await?;
    let id = web::parse(&id)?;
    let chunks = look(accounts.clone(), visitor, Some(id), |it| {
        let Some(Kind::File(content)) = it.tree.get(it.way[0]).map(|node| node.kind) else {
            return Err(not_found());
        };
        let chunks = it.server.chunks(content)?;
        chunks.ok_or_else(|| io::Error::other("the journal has no chunks for it").into())
    });
    let chunks = chunks.await?;
    // This also ends when the link ends, or when the file is moved out of the folder.
    let read = move |hash| {
        look(accounts.clone(), visitor, Some(id), move |it| {
            Ok(it.server.store.get(&hash)?)
        })
    };
    Ok(web::send_file(chunks, place, read))
}

#[derive(Deserialize)]
struct Make {
    id: String,
    days: i64,
    password: Option<String>,
}

/// The only time that anybody sees the token.
#[derive(Serialize)]
struct Made {
    id: String,
    token: String,
}

async fn make(State(accounts): Shared, Ask(who, ask): Ask<Make>) -> Result<Response, Failure> {
    let password = ask.password;
    if !(1..=LONGEST).contains(&ask.days) {
        return Ok(StatusCode::BAD_REQUEST.into_response());
    }
    let is_short = |it: &String| it.chars().count() < SHORTEST_PASSWORD;
    if password.as_ref().is_some_and(is_short) {
        return Ok(why(StatusCode::BAD_REQUEST, "short"));
    }
    let item = web::parse(&ask.id)?;
    // The root is not in the tree, so nobody can share everything.
    let seen = move |_, server: &Server| {
        let (tree, end) = server.look()?;
        Ok(tree.get(item).map(|_| end.seen))
    };
    let seen = with_files(accounts.clone(), who.token, None, seen).await?;
    let seen = seen.ok_or_else(not_found)?;
    let password = match password {
        None => None,
        Some(password) => {
            let line = [accounts.visits.passwords.all.clone()];
            let in_line = Place::take(line, 1, PATIENCE).await.ok_or(Error::Busy)?;
            let turn = turn_to_hash().await?;
            let hashed = aside(move || {
                let _turn = (turn, in_line);
                Ok(accounts::hash(&password)?.to_string())
            });
            Some(hashed.await?)
        }
    };
    let made = aside(move || accounts.make_link(&who.token, item, seen, ask.days, password));
    Ok(match made.await? {
        Some((link, token)) => {
            let (id, token) = (write_link(link), Hash::from_bytes(token).to_string());
            Json(Made { id, token }).into_response()
        }
        None => why(StatusCode::CONFLICT, "links"),
    })
}

#[derive(Serialize)]
struct Links {
    links: Vec<Link>,
}

#[derive(Serialize)]
struct Link {
    id: String,
    /// Where it is now. `None` if it was deleted. Then nobody sees anything there any more.
    path: Option<String>,
    password: bool,
    ends: i64,
}

async fn list(State(accounts): Shared, Session(who): Session) -> Result<Json<Links>, Failure> {
    let same = accounts.clone();
    let work = move |_, server: &Server| {
        let (tree, end) = server.look()?;
        let links = same.links(&who.token)?.into_iter();
        let links = links.map(|it| {
            let path = || web::whole_or_cut(history::path(&tree, it.item, web::LONGEST_PATH));
            let is_gone = is_gone(server, &tree, end.seen, it.item, it.seen)?;
            Ok(Link {
                id: write_link(it.link),
                path: (!is_gone).then(path),
                password: it.has_password,
                ends: it.ends,
            })
        });
        let links = links.collect::<Result<_, Error>>()?;
        Ok(Links { links })
    };
    Ok(Json(with_files(accounts, who.token, None, work).await?))
}

#[derive(Deserialize)]
struct End {
    id: String,
}

/// Without the password of the account, because nobody loses anything.
async fn end(State(accounts): Shared, Ask(who, End { id }): Ask<End>) -> Result<(), Failure> {
    // What is no link is over already.
    if let Ok(link) = parse_link(&id)
        && aside(move || accounts.end_link(&who.token, link)).await?
    {
        connection::end(&holder(link));
    }
    Ok(())
}

/// Those whose time is over are worth nothing anyway.
pub fn delete_expired(database: &Connection) -> rusqlite::Result<usize> {
    database.execute("DELETE FROM shares WHERE ends <= ?1", [seconds()])
}

/// For whoever runs the server. Without the name of the file.
fn note(what: &str, account: &str, link: i64) {
    let link = write_link(link);
    // As in `sign_ins`.
    let _ = writeln!(io::stderr(), "link {what}: {account:?} {link}");
}

/// What the database has about a link, for its owner.
struct Kept {
    link: i64,
    item: FileId,
    seen: i64,
    has_password: bool,
    ends: i64,
}

impl Accounts {
    /// `None` if the account has too many already.
    fn make_link(
        &self,
        by: &Token,
        item: FileId,
        seen: i64,
        days: i64,
        password: Option<String>,
    ) -> Result<Option<(i64, Token)>, Error> {
        let name = self.name(by)?;
        let token = random()?;
        let link = i64::from_ne_bytes(random()?);
        let pass = make_pass(&token, password.as_deref());
        {
            let mut database = lock(&self.database);
            let change = database.transaction_with_behavior(TransactionBehavior::Immediate)?;
            // It may have been signed out while the password was hashed.
            let (_, account) = accounts::find(&change, by)?;
            delete_expired(&change)?;
            let count = "SELECT count(*) FROM shares WHERE account = ?1";
            let count: i64 = change.query_row(count, [&account], |row| row.get(0))?;
            if count >= MOST {
                return Ok(None);
            }
            change.execute(
                "INSERT INTO shares (share, account, token, pass, item, seen, password, ends)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                (
                    link,
                    account,
                    key(&token),
                    key(pass.as_bytes()),
                    item.0.to_be_bytes(),
                    seen,
                    password,
                    seconds() + days * 86_400,
                ),
            )?;
            change.commit()?;
        }
        note("made", &name, link);
        Ok(Some((link, token)))
    }

    /// The one that ends first before the others.
    fn links(&self, by: &Token) -> Result<Vec<Kept>, Error> {
        let database = lock(&self.database);
        let (_, account) = accounts::find(&database, by)?;
        let mut links = database.prepare_cached(
            "SELECT share, item, seen, password IS NOT NULL, ends FROM shares
             WHERE account = ?1 AND ends > ?2 ORDER BY ends, share",
        )?;
        let links = links.query_map((account, seconds()), |row| {
            Ok(Kept {
                link: row.get(0)?,
                item: FileId(u128::from_be_bytes(row.get(1)?)),
                seen: row.get(2)?,
                has_password: row.get(3)?,
                ends: row.get(4)?,
            })
        })?;
        Ok(links.collect::<Result<_, _>>()?)
    }

    /// When this returns, the link is worth nothing, also for what is under way. False if it was nothing of
    /// this account.
    fn end_link(&self, by: &Token, link: i64) -> Result<bool, Error> {
        let name = self.name(by)?;
        let ended = {
            let database = lock(&self.database);
            let (_, account) = accounts::find(&database, by)?;
            let end = "DELETE FROM shares WHERE share = ?1 AND account = ?2";
            database.execute(end, (link, account))?
        };
        if ended > 0 {
            note("ended", &name, link);
        }
        Ok(ended > 0)
    }

    /// Which of these are worth nothing any more, for whatever reason.
    fn over(&self, links: Vec<i64>) -> Result<Vec<i64>, Error> {
        let database = lock(&self.database);
        let sql = "SELECT 1 FROM shares WHERE share = ?1 AND ends > ?2";
        let mut lasts = database.prepare_cached(sql)?;
        let mut over = Vec::new();
        for link in links {
            if !lasts.exists((link, seconds()))? {
                over.push(link);
            }
        }
        Ok(over)
    }

    /// What is stored of it, if the link has one.
    fn password_of_link(&self, link: i64, token: &Token) -> Result<Option<String>, Error> {
        lock(&self.database)
            .prepare_cached(
                "SELECT password FROM shares WHERE share = ?1 AND token = ?2 AND ends > ?3",
            )?
            .query_row((link, key(token), seconds()), |row| row.get(0))
            .optional()?
            .ok_or(Refusal::Denied.into())
    }

    /// The id of the account, what the link is for, and what the journal had when it was made.
    fn visit(&self, visitor: &Visitor) -> Result<(String, FileId, i64), Error> {
        let pass = key(visitor.pass.as_bytes());
        let row = |row: &Row| {
            let item = FileId(u128::from_be_bytes(row.get(1)?));
            Ok((row.get(0)?, item, row.get(2)?))
        };
        lock(&self.database)
            .prepare_cached(
                "SELECT account, item, seen FROM shares
                 WHERE share = ?1 AND pass = ?2 AND ends > ?3",
            )?
            .query_row((visitor.link, pass, seconds()), row)
            .optional()?
            .ok_or(Refusal::Denied.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wrong_passwords_count_for_one_link() {
        for _ in 1..GUESSES {
            assert!(!guess(1, true));
        }
        assert!(!guess(1, false) && guess(1, true) && guess(1, false));
        assert!(!guess(2, false));
    }
}
