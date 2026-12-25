//! What the web app asks for. A browser keeps nothing, so it gets one folder at a time instead of the
//! journal, and the server cuts files into chunks for it and puts them together again.

use std::{
    io::{self, Read},
    iter,
    sync::Arc,
    time::Duration,
};

use axum::{
    Json, Router,
    body::{Body, BodyDataStream, Bytes},
    extract::{DefaultBodyLimit, FromRequest, FromRequestParts, Path, Request, State},
    http::{HeaderMap, HeaderValue, StatusCode, Version, header, request::Parts},
    middleware::{Next, from_fn, map_response},
    response::{IntoResponse, Response},
    routing::{MethodRouter, get, post},
};
use blake3::{Hash, Hasher};
use engine::{Content, FileId, Kind, Node, Op};
use futures_util::{StreamExt, stream};
use protocol::{Refusal, Token};
use serde::{Deserialize, Serialize};
use tokio::{runtime::Handle, sync::Semaphore, task::spawn_blocking, time::timeout};

use crate::{
    Accounts, Error,
    network::{ONE_AT_A_TIME, Shared, aside},
};

/// `__Host-` makes browsers refuse it from any other computer, also from one with a similar name.
const COOKIE: &str = "__Host-token";

/// Scripts cannot read it, and it is never sent without TLS or by a page of somebody else.
const COOKIE_RULES: &str = "Path=/; Secure; HttpOnly; SameSite=Strict";

/// Only our own files run, and the browser refuses to make HTML out of a string.
const PAGE_POLICY: &str = "default-src 'none'; script-src 'self'; style-src 'self'; \
    connect-src 'self'; img-src blob:; base-uri 'none'; form-action 'none'; \
    frame-ancestors 'none'; require-trusted-types-for 'script'; trusted-types 'none'";

/// For everything else. If a browser shows a file anyway, it is not in our origin and runs nothing.
const FILE_POLICY: &str = "default-src 'none'; frame-ancestors 'none'; sandbox";

/// What the server reads from anybody, and how long that may take. Otherwise strangers could keep its
/// memory and its connections for ever.
const SMALL: usize = 64 * 1024;
const PATIENCE: Duration = Duration::from_secs(30);

/// In bytes. Linux allows no longer names, so a device there could never have the file.
const LONGEST_NAME: usize = 255;

pub fn routes() -> Router<Arc<Accounts>> {
    Router::new()
        .route(
            "/web/login",
            post(login).layer(DefaultBodyLimit::max(SMALL)),
        )
        .route("/web/logout", post(logout))
        .route("/web/folder/{id}", get(folder))
        .route("/web/file/{id}", get(file))
        .route("/web/upload", post(upload))
        .layer(from_fn(only_for_the_app))
        .route(
            "/",
            page("text/html", include_str!("../../../web/index.html")),
        )
        .route(
            "/style.css",
            page("text/css", include_str!("../../../web/style.css")),
        )
        .route(
            "/app.js",
            page("text/javascript", include_str!("../../../web/dist/app.js")),
        )
        .route(
            "/api.js",
            page("text/javascript", include_str!("../../../web/dist/api.js")),
        )
        .layer(map_response(protect))
}

fn page(kind: &'static str, content: &'static str) -> MethodRouter<Arc<Accounts>> {
    let headers = [
        (header::CONTENT_TYPE, kind),
        (header::CONTENT_SECURITY_POLICY, PAGE_POLICY),
    ];
    get(move || async move { (headers, content) })
}

async fn protect(mut response: Response) -> Response {
    let headers = response.headers_mut();
    for (name, value) in [
        (header::CACHE_CONTROL, "no-store"),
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
    headers
        .entry(header::CONTENT_SECURITY_POLICY)
        .or_insert(HeaderValue::from_static(FILE_POLICY));
    response
}

/// The browser adds the cookie, whichever page asks. It also says which one that is, and no page can
/// change what it says.
async fn only_for_the_app(request: Request, next: Next) -> Response {
    let from = request.headers().get("sec-fetch-site");
    if from.is_some_and(|from| from == "same-origin") {
        next.run(request).await
    } else {
        StatusCode::FORBIDDEN.into_response()
    }
}

#[derive(Deserialize)]
struct Login {
    name: String,
    password: String,
    /// What its user sees in the list of devices.
    device: String,
}

async fn login(State(accounts): Shared, request: Request) -> Result<Response, Failure> {
    let Json(login) = match timeout(PATIENCE, Json::<Login>::from_request(request, &())).await {
        Ok(Ok(login)) => login,
        Ok(Err(wrong)) => return Ok(wrong.into_response()),
        Err(_) => return Ok(StatusCode::REQUEST_TIMEOUT.into_response()),
    };
    let permit = ONE_AT_A_TIME.acquire().await;
    let token = aside(move || {
        let _permit = permit;
        accounts.login(&login.name, &login.password, &login.device)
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
}

#[derive(Serialize)]
struct Entry {
    id: String,
    name: String,
    folder: bool,
}

impl Entry {
    fn new((id, node): (FileId, &Node)) -> Self {
        Self {
            id: format!("{:032x}", id.0),
            name: node.name.clone(),
            folder: node.kind == Kind::Folder,
        }
    }
}

async fn folder(
    State(accounts): Shared,
    Session(token): Session,
    Path(id): Path<String>,
) -> Result<Json<Folder>, Failure> {
    let folder = aside(move || {
        let id = parse(&id)?;
        let (_, server) = accounts.enter(&token)?;
        server.look(|tree| {
            let node = |id| Some((id, tree.get(id)?));
            if id != FileId::ROOT && node(id).is_none_or(|(_, node)| node.kind != Kind::Folder) {
                return Err(not_found());
            }
            let above = iter::successors(node(id), |(_, child)| node(child.parent));
            let mut path: Vec<_> = above.map(Entry::new).collect();
            path.reverse();
            let entries = tree.children(id).map(Entry::new).collect();
            Ok(Folder { path, entries })
        })?
    })
    .await?;
    Ok(Json(folder))
}

/// If a chunk is damaged, the answer breaks off, so the browser never takes it for the whole file.
async fn file(
    State(accounts): Shared,
    Session(token): Session,
    version: Version,
    Path(id): Path<String>,
) -> Result<Response, Failure> {
    // In HTTP/1.0, only the end of the connection says where a file ends, so half of one looks like a
    // whole one. Some proxies ask like this.
    if version < Version::HTTP_11 {
        return Ok(StatusCode::HTTP_VERSION_NOT_SUPPORTED.into_response());
    }
    let same = accounts.clone();
    let (server, chunks) = aside(move || {
        let id = parse(&id)?;
        let (_, server) = same.enter(&token)?;
        let Some(Kind::File(content)) = server.look(|tree| Some(tree.get(id)?.kind))? else {
            return Err(not_found());
        };
        let chunks = server.chunks(content)?;
        let chunks = chunks.ok_or_else(|| io::Error::other("the journal has no chunks for it"))?;
        Ok((server, chunks))
    })
    .await?;
    let chunks = stream::iter(chunks).then(move |hash| {
        let (accounts, server) = (accounts.clone(), server.clone());
        let read = move || {
            // Somebody may have locked out the browser since the last one.
            let denied = |error: Error| io::Error::other(format!("{error:?}"));
            accounts.find(&token).map_err(denied)?;
            server.store.get(&hash)
        };
        async move { spawn_blocking(read).await? }
    });
    // Never the real type: only the app decides what is shown, and how.
    let headers = [
        (header::CONTENT_TYPE, "application/octet-stream"),
        (header::CONTENT_DISPOSITION, "attachment"),
    ];
    Ok((headers, Body::from_stream(chunks)).into_response())
}

/// Where an uploaded file goes. This is in a header, as JSON that is only ASCII. In the address, the
/// name would be in the logs of the proxy.
#[derive(Deserialize)]
struct Place {
    /// New and random, as on every device.
    id: String,
    parent: String,
    name: String,
}

/// Each one keeps a thread until its last byte is there, also over a slow line. Everybody else needs
/// threads too, so there must always be some left.
static UPLOADS: Semaphore = Semaphore::const_new(64);

/// Then the browser is gone, and its place is for the next one. As long as something arrives, an
/// upload may take as long as it needs.
const SILENCE: Duration = Duration::from_secs(30);

async fn upload(
    State(accounts): Shared,
    Session(token): Session,
    headers: HeaderMap,
    body: Body,
) -> Result<Response, Failure> {
    let place = headers.get("cloud-file");
    let place = place.and_then(|place| serde_json::from_slice::<Place>(place.as_bytes()).ok());
    let place = place.filter(|place| place.name.len() <= LONGEST_NAME);
    let Some(Place { id, parent, name }) = place else {
        return Ok(StatusCode::BAD_REQUEST.into_response());
    };
    let permit = UPLOADS.acquire().await;
    aside(move || {
        let _permit = permit;
        let (id, parent) = (parse(&id)?, parse(&parent)?);
        let (device, server) = accounts.enter(&token)?;
        let (mut hasher, mut chunks) = (Hasher::new(), Vec::new());
        for chunk in storage::chunks(Upload::new(body)) {
            let chunk = chunk?;
            // Otherwise a browser that was locked out could go on until the disk is full.
            accounts.find(&token)?;
            hasher.update(&chunk);
            chunks.push(server.store.put(&chunk)?);
        }
        let op = Op::Create {
            id,
            parent,
            name,
            kind: Kind::File(Content(hasher.finalize().into())),
        };
        server.create(device, op, chunks)
    })
    .await?;
    Ok(StatusCode::OK.into_response())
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
    type Rejection = Failure;

    async fn from_request_parts(
        parts: &mut Parts,
        accounts: &Arc<Accounts>,
    ) -> Result<Self, Failure> {
        let cookies = parts.headers.get_all(header::COOKIE);
        let token = cookies
            .iter()
            .flat_map(|cookies| cookies.as_bytes().split(|&byte| byte == b';'))
            .filter_map(|cookie| cookie.trim_ascii().strip_prefix(COOKIE.as_bytes()))
            .find_map(|token| Hash::from_hex(token.strip_prefix(b"=")?).ok())
            .ok_or(Refusal::Denied)?;
        let accounts = accounts.clone();
        aside(move || accounts.find(token.as_bytes())).await?;
        Ok(Self(token.into()))
    }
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
        use engine::Error::{IdTaken, InvalidName, NameTaken, NotFound};
        use engine::Error::{ParentNotAFolder, ParentNotFound};
        let status = match self.0 {
            Error::Refused(Refusal::Denied) => StatusCode::UNAUTHORIZED,
            Error::Refused(Refusal::Op(InvalidName)) => StatusCode::BAD_REQUEST,
            Error::Refused(Refusal::Op(NameTaken | IdTaken)) => StatusCode::CONFLICT,
            Error::Refused(Refusal::Op(NotFound | ParentNotFound | ParentNotAFolder)) => {
                StatusCode::NOT_FOUND
            }
            error => {
                eprintln!("{error:?}");
                StatusCode::INTERNAL_SERVER_ERROR
            }
        };
        status.into_response()
    }
}
