//! What the web app asks for. A browser keeps nothing, so it gets one folder at a time instead of the
//! journal, and the server cuts files into chunks for it and puts them together again.

use std::{
    collections::HashMap,
    future::ready,
    io::{self, ErrorKind, Read},
    iter,
    ops::Not,
    sync::Arc,
    time::Duration,
};

use axum::{
    Json, Router,
    body::{Body, BodyDataStream, Bytes},
    extract::{DefaultBodyLimit, FromRequest, FromRequestParts, Path, Query, Request, State},
    http::{HeaderMap, HeaderValue, StatusCode, Version, header, request::Parts},
    middleware::{Next, from_fn},
    response::{IntoResponse, Response},
    routing::{MethodRouter, get, post},
};
use blake3::{Hash, Hasher};
use engine::{Content, FileId, Kind, Node, Op, Tree};
use futures_util::{StreamExt, stream};
use percent_encoding::percent_decode;
use protocol::{Cursor, LIMIT, Refusal, Token};
use rusqlite::{Connection, ErrorCode};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use tokio::{runtime::Handle, sync::Semaphore, time::timeout};
use unicode_normalization::UnicodeNormalization;

use crate::{
    Accounts, Error, Server,
    history::{self, Detail},
    lock,
    network::{HALF, LISTS, ONE_AT_A_TIME, PATIENCE, SMALL, Shared, aside, with_files},
    refuse_foreign,
};

/// `__Host-` makes browsers refuse it from any other computer, also from one with a similar name.
const COOKIE: &str = "__Host-token";

/// Scripts cannot read it, and it is never sent without TLS or by a page of somebody else.
const COOKIE_RULES: &str = "Path=/; Secure; HttpOnly; SameSite=Strict";

/// Only our own files run, and the browser refuses to make HTML out of a string. What it shows of a
/// file is a copy in its memory.
const APP_POLICY: &str = "default-src 'none'; script-src 'self'; style-src 'self'; \
    connect-src 'self'; img-src blob:; font-src 'self'; frame-src blob:; base-uri 'none'; \
    form-action 'none'; frame-ancestors 'none'; require-trusted-types-for 'script'; \
    trusted-types 'none'";

/// Nothing runs there.
const SITE_POLICY: &str = "default-src 'none'; style-src 'self'; img-src 'self'; font-src 'self'; \
    base-uri 'none'; form-action 'none'; frame-ancestors 'none'";

/// For everything else. If a browser shows a file anyway, it is not in our origin and runs nothing.
const FILE_POLICY: &str = "default-src 'none'; frame-ancestors 'none'; sandbox";

/// In bytes. Linux allows no longer names, so a device there could never have the file.
const LONGEST_NAME: usize = 255;

pub fn routes() -> Router<Arc<Accounts>> {
    let limited = || DefaultBodyLimit::max(LIMIT);
    Router::new()
        .route(
            "/web/login",
            post(login).layer(DefaultBodyLimit::max(SMALL)),
        )
        .route("/web/logout", post(logout))
        .route("/web/folder/{id}", get(folder))
        .route("/web/file/{id}", get(file))
        .route("/web/upload", post(upload))
        .route("/web/create", post(create).layer(limited()))
        .route("/web/move", post(relocate).layer(limited()))
        .route("/web/delete", post(delete).layer(limited()))
        .route("/web/versions/{id}", get(versions))
        .route("/web/deleted", get(deleted))
        .route("/web/recent", get(recent))
        .route("/web/search", get(search))
        .route("/web/devices", get(devices))
        .route("/web/restore", post(restore).layer(limited()))
        .layer(from_fn(only_for_the_app))
        .merge(pages())
        .layer(from_fn(protect))
}

/// The address, the type and the bytes of every file of the website and of the app. See `build.rs`.
const FILES: &[(&str, &str, &[u8])] = include!(concat!(env!("OUT_DIR"), "/files.rs"));

/// What users call all this. It is nowhere else, so that it can be changed.
const NAME: &str = include_str!("../../../web/name.txt");

fn pages() -> Router<Arc<Accounts>> {
    let name = NAME.trim().replace('&', "&amp;").replace('<', "&lt;");
    let name = name.replace('"', "&quot;");
    FILES
        .iter()
        .fold(Router::new(), |router, &(address, kind, content)| {
            let content: Bytes = match str::from_utf8(content) {
                Ok(page) if kind == "text/html" => page.replace("{{name}}", &name).into(),
                _ => Bytes::from_static(content),
            };
            let is_site = address == "/" || address.starts_with("/site/");
            let policy = if is_site { SITE_POLICY } else { APP_POLICY };
            router.route(address, page(kind, policy, content))
        })
}

/// The browser asks every time whether it still has the newest one, because the address stays the same
/// after an update.
fn page(kind: &'static str, policy: &'static str, content: Bytes) -> MethodRouter<Arc<Accounts>> {
    let tag = format!("\"{}\"", blake3::hash(&content));
    get(move |request: HeaderMap| async move {
        let known = request.get(header::IF_NONE_MATCH);
        // A proxy that compresses it puts something in front of the tag.
        let is_known = known.is_some_and(|it| it.to_str().is_ok_and(|it| it.contains(&tag)));
        let headers = [
            (header::CONTENT_TYPE, kind.into()),
            (header::CONTENT_SECURITY_POLICY, policy.into()),
            (header::CACHE_CONTROL, "no-cache".into()),
            (header::ETAG, tag),
        ];
        if is_known {
            (StatusCode::NOT_MODIFIED, headers).into_response()
        } else {
            (headers, content).into_response()
        }
    })
}

async fn protect(request: Request, next: Next) -> Response {
    let proxy = request.headers().get("x-forwarded-proto");
    let has_tls = proxy.is_some_and(|it| it == "https");
    let mut response = next.run(request).await;
    let headers = response.headers_mut();
    if has_tls {
        // For a year the browser never asks without TLS again, where anybody on the way could answer. Not
        // for the names below this one, because they belong to others.
        let value = HeaderValue::from_static("max-age=31536000");
        headers.insert(header::STRICT_TRANSPORT_SECURITY, value);
    }
    for (name, value) in [
        (header::REFERRER_POLICY, "no-referrer"),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
    ] {
        headers.insert(name, HeaderValue::from_static(value));
    }
    headers.insert(
        "cross-origin-opener-policy",
        HeaderValue::from_static("same-origin"),
    );
    headers.insert(
        "cross-origin-resource-policy",
        HeaderValue::from_static("same-origin"),
    );
    for (name, value) in [
        (header::CACHE_CONTROL, "no-store"),
        (header::CONTENT_SECURITY_POLICY, FILE_POLICY),
    ] {
        headers
            .entry(name)
            .or_insert(HeaderValue::from_static(value));
    }
    response
}

/// The browser adds the cookie, whichever page asks. It also says which one that is, and no page can
/// change what it says.
async fn only_for_the_app(request: Request, next: Next) -> Response {
    if is_from_the_app(request.headers()) {
        next.run(request).await
    } else {
        StatusCode::FORBIDDEN.into_response()
    }
}

pub fn is_from_the_app(headers: &HeaderMap) -> bool {
    let from = headers.get("sec-fetch-site");
    from.is_some_and(|from| from == "same-origin")
}

#[derive(Deserialize)]
struct Login {
    name: String,
    password: String,
    /// What its user sees in the list of devices.
    device: String,
}

/// The body of a request, unless it takes too long. A form cannot send this: it has another type.
async fn json<T: DeserializeOwned>(request: Request) -> Result<T, Response> {
    match timeout(PATIENCE, Json::from_request(request, &())).await {
        Ok(Ok(Json(value))) => Ok(value),
        Ok(Err(wrong)) => Err(wrong.into_response()),
        Err(_) => Err(StatusCode::REQUEST_TIMEOUT.into_response()),
    }
}

async fn login(State(accounts): Shared, request: Request) -> Result<Response, Failure> {
    let login: Login = match json(request).await {
        Ok(login) => login,
        Err(wrong) => return Ok(wrong),
    };
    let permit = ONE_AT_A_TIME.acquire().await;
    let token = aside(move || {
        let _permit = permit;
        accounts.login_browser(&login.name, &login.password, &login.device)
    })
    .await?;
    let cookie = format!("{COOKIE}={}; {COOKIE_RULES}", Hash::from_bytes(token));
    Ok([(header::SET_COOKIE, cookie)].into_response())
}

async fn logout(State(accounts): Shared, Session(token): Session) -> Result<Response, Failure> {
    aside(move || accounts.revoke(&token, accounts.find(&token)?.0)).await?;
    let cookie = format!("{COOKIE}=; {COOKIE_RULES}; Max-Age=0");
    Ok([(header::SET_COOKIE, cookie)].into_response())
}

#[derive(Serialize)]
struct Folder {
    /// The way to it, itself included, without the root.
    path: Vec<Entry>,
    entries: Vec<Entry>,
    /// What the journal was like. The browser gives it back with every change, see [`Seen`].
    seen: String,
}

#[derive(Serialize)]
struct Entry {
    id: String,
    name: String,
    folder: bool,
    size: Option<i64>,
    changed: Option<i64>,
    /// How many are in a folder and all those in it. Left out if that would take too long.
    #[serde(skip_serializing_if = "Option::is_none")]
    files: Option<usize>,
}

/// How much the server looks at to count the files in the folders of one answer.
const COUNTED: usize = 200_000;

/// `left` is how much of [`COUNTED`] there is still.
fn count_files(tree: &Tree, folder: FileId, left: &mut usize) -> Option<usize> {
    let (mut folders, mut files) = (vec![folder], 0);
    while let Some(folder) = folders.pop() {
        for (id, node) in tree.children(folder) {
            *left = left.checked_sub(1)?;
            match node.kind {
                Kind::Folder => folders.push(id),
                Kind::File(_) => files += 1,
            }
        }
    }
    Some(files)
}

/// In bytes, in a list. Folders can be in each other without an end, but no program on Linux can open a
/// longer path.
const LONGEST_PATH: usize = 4096;

/// With the place where it is, for a list of files from everywhere.
#[derive(Serialize)]
struct Found {
    #[serde(flatten)]
    entry: Entry,
    parent: String,
    path: String,
    /// Whether `path` has only the last names, because it would be longer than [`LONGEST_PATH`].
    #[serde(skip_serializing_if = "Not::not")]
    cut: bool,
}

impl Found {
    fn new(database: &Connection, seen: i64, tree: &Tree, id: FileId) -> Result<Self, Error> {
        let node = tree.get(id).ok_or_else(not_found)?;
        let (path, is_whole) = history::path(tree, id, LONGEST_PATH);
        Ok(Self {
            entry: Entry::new(database, seen, id, node)?,
            parent: write_id(node.parent),
            path: if is_whole {
                path
            } else {
                format!("…/{path}")
            },
            cut: !is_whole,
        })
    }
}

impl Entry {
    /// As it was when the journal had `seen` entries.
    fn new(database: &Connection, seen: i64, id: FileId, node: &Node) -> Result<Self, Error> {
        let Detail { size, time } = history::last_change(database, id, seen)?;
        Ok(Self {
            id: write_id(id),
            name: node.name.clone(),
            folder: node.kind == Kind::Folder,
            size,
            changed: time,
            files: None,
        })
    }
}

async fn folder(
    State(accounts): Shared,
    Session(token): Session,
    Path(id): Path<String>,
) -> Result<Json<Folder>, Failure> {
    let folder = with_files(accounts, token, None, move |_, server| {
        let id = parse(&id)?;
        let (tree, end) = server.look()?;
        let node = |id| Some((id, tree.get(id)?));
        if id != FileId::ROOT && node(id).is_none_or(|(_, node)| node.kind != Kind::Folder) {
            return Err(not_found());
        }
        let database = lock(&server.details);
        let entry = |(id, node)| Entry::new(&database, end.seen, id, node);
        let above = iter::successors(node(id), |(_, child)| node(child.parent));
        let mut path = above.map(entry).collect::<Result<Vec<_>, _>>()?;
        path.reverse();
        let mut left = COUNTED;
        let entries = tree.children(id).map(|(id, node)| {
            let mut entry = entry((id, node))?;
            if entry.folder {
                entry.files = count_files(&tree, id, &mut left);
            }
            Ok::<_, Error>(entry)
        });
        Ok(Folder {
            path,
            entries: entries.collect::<Result<_, _>>()?,
            seen: write_seen(end),
        })
    })
    .await?;
    Ok(Json(folder))
}

#[derive(Deserialize)]
struct Wanted {
    /// The current one if this is not there.
    version: Option<i64>,
}

/// Each one keeps a few megabytes until its last byte is sent, for as long as the browser does not read them.
static DOWNLOADS: Semaphore = Semaphore::const_new(64);

/// So that one account cannot keep all of [`DOWNLOADS`].
pub const DOWNLOADS_OF_ONE: usize = 16;

/// If a chunk is damaged, the answer breaks off, so the browser never takes it for the whole file.
async fn file(
    State(accounts): Shared,
    Session(token): Session,
    protocol: Version,
    Path(id): Path<String>,
    Query(Wanted { version }): Query<Wanted>,
) -> Result<Response, Failure> {
    // In HTTP/1.0, only the end of the connection says where a file ends, so half of one looks like a
    // whole one. Some proxies ask like this.
    if protocol < Version::HTTP_11 {
        return Ok(StatusCode::HTTP_VERSION_NOT_SUPPORTED.into_response());
    }
    let same = accounts.clone();
    let (_, server) = aside(move || same.enter(&token)).await?;
    let places = timeout(PATIENCE, async {
        // In this order for the same reason as in `wait_for_place`.
        let own = server.downloads.clone().acquire_owned().await;
        (own, DOWNLOADS.acquire().await)
    });
    // Nobody can say when one of the others ends: the user may have paused them.
    let Ok(places) = places.await else {
        return Ok(why(StatusCode::SERVICE_UNAVAILABLE, "busy"));
    };
    let chunks = with_files(accounts.clone(), token, None, move |_, server| {
        let id = parse(&id)?;
        let content = match version {
            // It says which file it is of. That can be another one, which was at the same path before.
            Some(version) => history::content(&lock(&server.details), version)?,
            None => match server.look()?.0.get(id).map(|node| node.kind) {
                Some(Kind::File(content)) => Some(content),
                _ => None,
            },
        };
        match server.chunks(content.ok_or_else(not_found)?)? {
            Some(chunks) => Ok(chunks),
            // An old one may be gone.
            None if version.is_some() => Err(not_found()),
            None => Err(io::Error::other("the journal has no chunks for it").into()),
        }
    })
    .await?;
    let chunks = stream::iter(chunks).then(move |hash| {
        // They are given back with the stream, also if the browser hangs up.
        let _places = &places;
        // This also notices if somebody has locked out the browser since the last one.
        let read = move |_, server: &Server| Ok(server.store.get(&hash)?);
        let chunk = with_files(accounts.clone(), token, None, read);
        async {
            chunk
                .await
                .map_err(|error| io::Error::other(format!("{error:?}")))
        }
    });
    // Never the real type: only the app decides what is shown, and how.
    let headers = [
        (header::CONTENT_TYPE, "application/octet-stream"),
        (header::CONTENT_DISPOSITION, "attachment"),
    ];
    Ok((headers, Body::from_stream(chunks)).into_response())
}

/// Where something new goes. For an upload this is in a header, as JSON that is only ASCII. In the
/// address, the name would be in the logs of the proxy.
#[derive(Deserialize)]
struct Place {
    /// New and random, as on every device.
    id: String,
    parent: String,
    name: String,
}

/// What a change is about, and what its user knows of it.
#[derive(Deserialize)]
struct Seen {
    id: String,
    /// From [`Folder::seen`].
    seen: String,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Uploaded {
    New(Place),
    Version(Seen),
}

/// Each one keeps a thread until its last byte is there, also over a slow line. Everybody else needs
/// threads too, so there must always be some left. They have none of the places of the devices, which
/// would wait for them otherwise.
static UPLOADS: Semaphore = Semaphore::const_new(64);

/// So that one account cannot keep all of [`UPLOADS`].
pub const UPLOADS_OF_ONE: usize = 16;

/// Then the browser is gone, and its place is for the next one. As long as something arrives, an
/// upload may take as long as it needs.
const SILENCE: Duration = Duration::from_secs(30);

async fn upload(
    State(accounts): Shared,
    session: Result<Session, Response>,
    headers: HeaderMap,
    body: Body,
) -> Result<Response, Failure> {
    let token = match session {
        Ok(Session(token)) => token,
        Err(refused) => {
            read_the_rest(body);
            return Ok(refused);
        }
    };
    let place = headers.get("lagune-file");
    let Some(place) =
        place.and_then(|place| serde_json::from_slice::<Uploaded>(place.as_bytes()).ok())
    else {
        return Ok(StatusCode::BAD_REQUEST.into_response());
    };
    if let Uploaded::New(place) = &place {
        check_len(&place.name)?;
    }
    let same = accounts.clone();
    let (device, server) = aside(move || same.enter(&token)).await?;
    let len = headers.get(header::CONTENT_LENGTH);
    let len = len.and_then(|len| len.to_str().ok()?.parse().ok());
    // This waits for the journal, so it needs a place as any other question.
    let work = move |_, server: &Server| foresee(server, &place, len).map(|()| place);
    let foreseen = with_files(accounts.clone(), token, None, work);
    let place = match foreseen.await {
        Ok(place) => place,
        Err(error) => {
            read_the_rest(body);
            return Err(error.into());
        }
    };
    // In this order for the same reason as in `wait_for_place`.
    let own = server.uploads.clone().acquire_owned().await;
    let shared = UPLOADS.acquire().await;
    aside(move || {
        let _places = (own, shared);
        let (mut hasher, mut chunks) = (Hasher::new(), Vec::new());
        for chunk in storage::chunks(Upload::new(body)) {
            let chunk = chunk?;
            // Otherwise a browser that was locked out could go on until the disk is full.
            accounts.find(&token)?;
            hasher.update(&chunk);
            chunks.push(server.store.put(&chunk)?);
        }
        let content = Content(hasher.finalize().into());
        match place {
            Uploaded::New(place) => {
                let op = place.create(Kind::File(content))?;
                server.create(device, op, chunks)
            }
            Uploaded::Version(Seen { id, seen }) => {
                server.replace(device, parse(&id)?, parse_seen(&seen)?, content, chunks)
            }
        }
    })
    .await?;
    Ok(StatusCode::OK.into_response())
}

/// Some browsers only look at an answer after all is sent, and lose it if the server hangs up.
fn read_the_rest(body: Body) {
    let rest = body.into_data_stream().take_while(|it| ready(it.is_ok()));
    tokio::spawn(timeout(PATIENCE, rest.for_each(|_| ready(()))));
}

impl Place {
    fn create(&self, kind: Kind) -> Result<Op, Error> {
        Ok(Op::Create {
            id: parse(&self.id)?,
            parent: parse(&self.parent)?,
            name: self.name.clone(),
            kind,
        })
    }
}

/// Fails if an upload of `len` bytes will be refused in the end, so that nobody waits for hours before they
/// hear that a name is taken. Only a courtesy: what counts is the check when all is there.
fn foresee(server: &Server, place: &Uploaded, len: Option<i64>) -> Result<(), Error> {
    // Nobody knows the content yet, and no check looks at it.
    let content = Content([0; 32]);
    let op = match place {
        Uploaded::New(place) => place.create(Kind::File(content))?,
        Uploaded::Version(Seen { id, .. }) => Op::Edit {
            id: parse(id)?,
            content,
        },
    };
    refuse_foreign(&op)?;
    let (tree, end) = server.look()?;
    let Err(refused) = tree.check(&op) else {
        return Ok(());
    };
    // A second try for a file that is there is no error, see [`Server::create`].
    if let Op::Create { parent, name, .. } = &op
        && let Some(there) = tree.at(*parent, name)
        && tree
            .get(there)
            .is_some_and(|node| node.kind != Kind::Folder)
    {
        let size = history::last_change(&lock(&server.details), there, end.seen)?.size;
        if size.is_none() || len.is_none() || size == len {
            return Ok(());
        }
    }
    Err(Refusal::Op(refused).into())
}

async fn create(State(accounts): Shared, Ask(token, place): Ask<Place>) -> Result<(), Failure> {
    check_len(&place.name)?;
    let work = move |device, server: &Server| {
        let op = place.create(Kind::Folder)?;
        server.create(device, op, Vec::new())
    };
    Ok(with_files(accounts, token, None, work).await?)
}

#[derive(Deserialize)]
struct Move {
    #[serde(flatten)]
    place: Place,
    seen: String,
}

async fn relocate(State(accounts): Shared, Ask(token, ask): Ask<Move>) -> Result<(), Failure> {
    let Place { id, parent, name } = ask.place;
    check_len(&name)?;
    let work = move |device, server: &Server| {
        let (id, parent, seen) = (parse(&id)?, parse(&parent)?, parse_seen(&ask.seen)?);
        server.relocate(device, id, parent, name, seen)
    };
    Ok(with_files(accounts, token, None, work).await?)
}

async fn delete(State(accounts): Shared, Ask(token, ask): Ask<Seen>) -> Result<(), Failure> {
    let work = move |device, server: &Server| {
        server.delete(device, parse(&ask.id)?, parse_seen(&ask.seen)?)
    };
    Ok(with_files(accounts, token, None, work).await?)
}

#[derive(Serialize)]
struct Versions {
    /// As in [`Folder`].
    seen: String,
    path: String,
    versions: Vec<OldVersion>,
}

#[derive(Serialize)]
struct OldVersion {
    version: i64,
    size: Option<i64>,
    changed: Option<i64>,
    device: Option<String>,
    current: bool,
}

async fn versions(
    State(accounts): Shared,
    Session(token): Session,
    Path(id): Path<String>,
) -> Result<Json<Versions>, Failure> {
    let same = accounts.clone();
    let versions = with_files(accounts, token, Some(&LISTS), move |_, server| {
        let id = parse(&id)?;
        // Before the versions: nobody has seen what comes in between, even if it is in the list.
        let (tree, end) = server.look()?;
        if tree.get(id).is_none_or(|node| node.kind == Kind::Folder) {
            return Err(not_found());
        }
        let path = tree.names(id).join("/");
        let names = names_of_devices(&same, &token)?;
        let mut versions = Vec::new();
        for version in server.versions(&path)? {
            let detail = history::of_entry(&lock(&server.details), version.number)?;
            versions.push(OldVersion {
                version: version.number,
                size: detail.size,
                changed: detail.time,
                device: names.get(&version.device).cloned(),
                current: version.is_current,
            });
        }
        Ok(Versions {
            seen: write_seen(end),
            path,
            versions,
        })
    })
    .await?;
    Ok(Json(versions))
}

#[derive(Serialize)]
struct DeletedFiles {
    /// As in [`Folder`].
    seen: String,
    files: Vec<DeletedFile>,
    /// How many are not in the list, because their path is longer than [`LONGEST_PATH`].
    #[serde(skip_serializing_if = "Option::is_none")]
    left_out: Option<usize>,
}

#[derive(Serialize)]
struct DeletedFile {
    path: String,
    version: i64,
    size: Option<i64>,
    /// When it was deleted, and by which device.
    changed: Option<i64>,
    device: Option<String>,
}

async fn deleted(
    State(accounts): Shared,
    Session(token): Session,
) -> Result<Json<DeletedFiles>, Failure> {
    let same = accounts.clone();
    let files = with_files(accounts, token, Some(&LISTS), move |_, server| {
        let names = names_of_devices(&same, &token)?;
        let mut files = Vec::new();
        // In this order for the same reason as in `versions`.
        let (_, end) = server.look()?;
        let read = |database: &_| history::deleted(database, LONGEST_PATH);
        let (deleted, left_out) = server.read_history(read)?;
        for file in deleted {
            let ago = |age: u64| history::seconds().saturating_sub_unsigned(age);
            files.push(DeletedFile {
                size: history::of_entry(&lock(&server.details), file.version)?.size,
                path: file.path,
                version: file.version,
                changed: file.age.map(ago),
                device: names.get(&file.device).cloned(),
            });
        }
        Ok(DeletedFiles {
            seen: write_seen(end),
            files,
            left_out: (left_out > 0).then_some(left_out),
        })
    })
    .await?;
    Ok(Json(files))
}

/// How many files a list from everywhere has at most.
const LONGEST_LIST: usize = 50;

#[derive(Serialize)]
struct Recent {
    files: Vec<Found>,
}

async fn recent(State(accounts): Shared, Session(token): Session) -> Result<Json<Recent>, Failure> {
    let recent = with_files(accounts, token, Some(&LISTS), |_, server| {
        let (tree, end) = server.look()?;
        // Among many deleted files it may have to look far back.
        let database = lock(&server.history);
        let ids = history::recent(&database, &tree, end.seen, LONGEST_LIST)?;
        let found = |id| Found::new(&database, end.seen, &tree, id);
        Ok(Recent {
            files: ids.into_iter().map(found).collect::<Result<_, _>>()?,
        })
    })
    .await?;
    Ok(Json(recent))
}

#[derive(Deserialize)]
struct Search {
    q: String,
}

#[derive(Serialize)]
struct Results {
    found: Vec<Found>,
}

/// Those that begin with the text come first.
async fn search(
    State(accounts): Shared,
    Session(token): Session,
    Query(Search { q }): Query<Search>,
) -> Result<Json<Results>, Failure> {
    let results = with_files(accounts, token, Some(&LISTS), move |_, server| {
        let text = fold(&q);
        let (tree, end) = server.look()?;
        let mut matches = Vec::new();
        for (id, node) in tree.iter().filter(|_| !text.is_empty()) {
            let name = fold(&node.name);
            if let Some(place) = name.find(&text) {
                matches.push((place > 0, name, id));
            }
        }
        matches.sort_unstable();
        matches.truncate(LONGEST_LIST);
        let database = lock(&server.details);
        let found = |(_, _, id)| Found::new(&database, end.seen, &tree, id);
        Ok(Results {
            found: matches.into_iter().map(found).collect::<Result<_, _>>()?,
        })
    })
    .await?;
    Ok(Json(results))
}

/// The same for names that differ only in upper and lower case, or in how a letter like `ä` is written:
/// macOS makes two characters of it. `ß` is like `ss`, as many write it.
fn fold(name: &str) -> String {
    if name.is_ascii() {
        return name.to_ascii_lowercase();
    }
    let name: String = name.chars().flat_map(char::to_lowercase).nfc().collect();
    name.replace('ß', "ss")
}

#[derive(Serialize)]
struct Devices {
    devices: Vec<Device>,
}

#[derive(Serialize)]
struct Device {
    name: String,
    seen: Option<i64>,
    /// `false` if it has not even heard of the newest state. Otherwise nobody here knows: it says what it
    /// has heard of, and not whether the files are on its disk already.
    current: Option<bool>,
}

async fn devices(
    State(accounts): Shared,
    Session(token): Session,
) -> Result<Json<Devices>, Failure> {
    let same = accounts.clone();
    let devices = with_files(accounts, token, None, move |_, server| {
        // In this order, or a device could look late that has heard of something newer.
        let (_, end) = server.look()?;
        let devices = same.known(&token)?.into_iter().map(|device| Device {
            name: device.name,
            seen: device.time,
            current: device
                .cursor
                .and_then(|cursor| (cursor.seen < end.seen).then_some(false)),
        });
        Ok(Devices {
            devices: devices.collect(),
        })
    })
    .await?;
    Ok(Json(devices))
}

/// Without those that were revoked or have signed out.
fn names_of_devices(accounts: &Accounts, token: &Token) -> Result<HashMap<i64, String>, Error> {
    Ok(accounts.devices(token)?.into_iter().collect())
}

#[derive(Deserialize)]
struct Restore {
    path: String,
    version: i64,
    /// Of the list that its user has looked at.
    seen: String,
}

#[derive(Serialize)]
struct Restored {
    /// `None` if somebody was so fast that it is not there any more.
    id: Option<String>,
}

async fn restore(
    State(accounts): Shared,
    Ask(token, ask): Ask<Restore>,
) -> Result<Json<Restored>, Failure> {
    // It verifies a file too.
    let restored = with_files(accounts, token, Some(&HALF), move |device, server| {
        let seen = parse_seen(&ask.seen)?;
        server.restore_unless_changed(device, &ask.path, ask.version, Some(seen))?;
        let id = history::find(&server.look()?.0, &ask.path);
        Ok(Restored {
            id: id.map(write_id),
        })
    })
    .await?;
    Ok(Json(restored))
}

/// Waits for the bytes, so it has to be on a thread that may do that. If the connection breaks, that
/// is an error and not the end, or half a file would look like a whole one.
struct Upload {
    body: BodyDataStream,
    arrived: Bytes,
    runtime: Handle,
}

impl Upload {
    fn new(body: Body) -> Self {
        Self {
            body: body.into_data_stream(),
            arrived: Bytes::new(),
            runtime: Handle::current(),
        }
    }
}

impl Read for Upload {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        while self.arrived.is_empty() {
            let next = timeout(SILENCE, self.body.next());
            match self.runtime.block_on(next)? {
                Some(bytes) => self.arrived = bytes.map_err(io::Error::other)?,
                None => return Ok(0),
            }
        }
        let len = self.arrived.len().min(buffer.len());
        buffer[..len].copy_from_slice(&self.arrived.split_to(len));
        Ok(len)
    }
}

fn check_len(name: &str) -> Result<(), Refusal> {
    match name.len() <= LONGEST_NAME {
        true => Ok(()),
        false => Err(Refusal::Op(engine::Error::InvalidName)),
    }
}

fn write_id(id: FileId) -> String {
    format!("{:032x}", id.0)
}

fn write_seen(end: Cursor) -> String {
    format!("{}-{}", end.seen, end.check)
}

/// What is not from [`write_seen`] is something that nobody has ever seen.
fn parse_seen(seen: &str) -> Result<Cursor, Error> {
    let (seen, check) = seen.split_once('-').ok_or(Error::Changed)?;
    Ok(Cursor {
        seen: seen.parse().map_err(|_| Error::Changed)?,
        check: Hash::from_hex(check).map_err(|_| Error::Changed)?,
    })
}

fn parse(id: &str) -> Result<FileId, Error> {
    let id = u128::from_str_radix(id, 16);
    id.map(FileId).map_err(|_| not_found())
}

fn not_found() -> Error {
    Refusal::Op(engine::Error::NotFound).into()
}

/// The token from the cookie. The routes of the devices do not look at cookies, and these here look
/// at nothing else.
struct Session(Token);

impl FromRequestParts<Arc<Accounts>> for Session {
    type Rejection = Response;

    async fn from_request_parts(
        parts: &mut Parts,
        accounts: &Arc<Accounts>,
    ) -> Result<Self, Response> {
        let cookies = parts.headers.get_all(header::COOKIE);
        let token = cookies
            .iter()
            .flat_map(|cookies| cookies.as_bytes().split(|&byte| byte == b';'))
            .filter_map(|cookie| cookie.trim_ascii().strip_prefix(COOKIE.as_bytes()))
            .find_map(|token| Hash::from_hex(token.strip_prefix(b"=")?).ok())
            .ok_or_else(|| Failure::from(Refusal::Denied).into_response())?;
        let accounts = accounts.clone();
        let name = aside(move || accounts.name(token.as_bytes())).await;
        let name = name.map_err(|error| Failure(error).into_response())?;
        // All windows of a browser have one cookie. If somebody else signs in with one of them, the others
        // still show the files of the first, and what is done there must not happen to those of the second.
        let is_same = match parts.headers.get("lagune-account") {
            Some(account) => percent_decode(account.as_bytes()).eq(name.bytes()),
            // A link cannot say it. Then somebody gets their own files.
            None => parts.method.is_safe(),
        };
        if is_same {
            Ok(Self(token.into()))
        } else {
            Err(why(StatusCode::UNAUTHORIZED, "other_account"))
        }
    }
}

/// The token from the cookie, and what the app asks. The token is checked before the body is read.
struct Ask<T>(Token, T);

impl<T: DeserializeOwned + Send> FromRequest<Arc<Accounts>> for Ask<T> {
    type Rejection = Response;

    async fn from_request(request: Request, accounts: &Arc<Accounts>) -> Result<Self, Response> {
        let (mut parts, body) = request.into_parts();
        let Session(token) = Session::from_request_parts(&mut parts, accounts).await?;
        Ok(Self(token, json(Request::from_parts(parts, body)).await?))
    }
}

fn why(status: StatusCode, error: &str) -> Response {
    (status, Json(serde_json::json!({ "error": error }))).into_response()
}

/// Unlike to a device, a refusal is a status, because a browser would save anything else as the file.
struct Failure(Error);

impl<E: Into<Error>> From<E> for Failure {
    fn from(error: E) -> Self {
        Self(error.into())
    }
}

impl IntoResponse for Failure {
    fn into_response(self) -> Response {
        use engine::Error::{IdTaken, InvalidName, MoveIntoItself, NameTaken, NotAFile, NotFound};
        use engine::Error::{NotEmpty, ParentNotAFolder, ParentNotFound};
        match self.0 {
            Error::Refused(Refusal::Denied) => StatusCode::UNAUTHORIZED.into_response(),
            Error::Changed => why(StatusCode::CONFLICT, "changed"),
            Error::Refused(Refusal::Op(error)) => match error {
                InvalidName => why(StatusCode::BAD_REQUEST, "name"),
                MoveIntoItself => why(StatusCode::BAD_REQUEST, "itself"),
                NameTaken | IdTaken => why(StatusCode::CONFLICT, "taken"),
                NotEmpty => why(StatusCode::CONFLICT, "changed"),
                NotFound | NotAFile | ParentNotFound | ParentNotAFolder => {
                    StatusCode::NOT_FOUND.into_response()
                }
            },
            error => {
                eprintln!("{error:?}");
                if is_disk_full(&error) {
                    StatusCode::INSUFFICIENT_STORAGE.into_response()
                } else {
                    StatusCode::INTERNAL_SERVER_ERROR.into_response()
                }
            }
        }
    }
}

fn is_disk_full(error: &Error) -> bool {
    match error {
        Error::Storage(error) => matches!(
            error.kind(),
            ErrorKind::StorageFull | ErrorKind::QuotaExceeded
        ),
        Error::Database(error) => error.sqlite_error_code() == Some(ErrorCode::DiskFull),
        _ => false,
    }
}
