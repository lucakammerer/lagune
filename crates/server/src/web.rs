//! What the web app asks for. A browser keeps nothing, so it gets one folder at a time instead of the
//! journal, and the server cuts files into chunks for it and puts them together again.

use std::{
    collections::HashMap,
    io::{self, ErrorKind, Read, Write},
    iter,
    ops::Not,
    sync::Arc,
    time::{Duration, Instant},
};

use axum::{
    Json, Router,
    body::{Body, BodyDataStream, Bytes},
    extract::{DefaultBodyLimit, FromRequest, FromRequestParts, Path, Query, Request, State},
    http::{
        Extensions, HeaderMap, HeaderValue, Method, StatusCode, Version, header, request::Parts,
    },
    middleware::{Next, from_fn, from_fn_with_state, map_response},
    response::{IntoResponse, Redirect, Response},
    routing::{MethodRouter, get, post},
};
use blake3::Hash;
use engine::{Content, FileId, Kind, Node, Op, Tree};
use futures_util::{StreamExt, stream};
use percent_encoding::percent_decode;
use protocol::{Cursor, LIMIT, Refusal, Token};
use rusqlite::Connection;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use tokio::{runtime::Handle, sync::Semaphore, time::timeout};
use unicode_normalization::UnicodeNormalization;

use crate::{
    Accounts, Error, Limit, SHORTEST_PASSWORD, Server, connection,
    demo::{self, Demo, Who},
    history::{self, Detail},
    lock,
    network::{
        self, ANSWERS_OF_ONE, HALF, LISTS, PATIENCE, SMALL, SOON, Shared, aside, read_login, tell,
        turn_to_hash, with_files,
    },
    places::{Place as Reserved, within},
    refuse_foreign, shares, sign_ins, space, trash,
    uploads::Partial,
};

/// The names of the cookie with the session. `__Host-` makes browsers refuse it from any other computer,
/// also from one with a similar name, and from a page in a folder. The first one is only for whoever sits
/// at the computer of the server, see [`is_here`].
const SESSION: &[&str; 2] = &["lagune-token", "__Host-token"];

/// The browser sends it with everything, but not if a page of somebody else has begun the request.
pub const SESSION_SITE: &str = "SameSite=Strict";

/// 180 days, after which the session is over in any case.
const LIFE: &str = "; Max-Age=15552000";

/// The same for a visitor of the demo. Whoever follows a link to it from elsewhere finds their files
/// again. Only the page itself can be reached like this, see [`only_for_the_app`].
const VISIT: &[&str; 2] = &["lagune-demo", "__Host-lagune-demo"];
const VISIT_SITE: &str = "SameSite=Lax";

/// Only our own files run, and the browser refuses to make HTML out of a string. What it shows of a
/// file is a copy in its memory. At the end belongs who may put it into a frame.
const APP_POLICY: &str = "default-src 'none'; script-src 'self'; style-src 'self'; \
    connect-src 'self'; img-src 'self' blob:; manifest-src 'self'; frame-src blob:; \
    base-uri 'none'; form-action 'none'; require-trusted-types-for 'script'; trusted-types 'none'; \
    frame-ancestors";

/// It shows the demo in a frame.
const SITE_POLICY: &str = "default-src 'none'; script-src 'self'; style-src 'self'; img-src 'self'; \
    frame-src 'self'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'; \
    require-trusted-types-for 'script'; trusted-types 'none'";

/// For everything else. If a browser shows a file anyway, it is not in our origin and runs nothing.
const FILE_POLICY: &str = "default-src 'none'; frame-ancestors 'none'; sandbox";

/// In bytes. Linux allows no longer names, so a device there could never have the file.
const LONGEST_NAME: usize = 255;

/// The app with its page at `base`, which ends with a slash. The app itself does not know where it is.
pub fn routes(base: &str, accounts: &Arc<Accounts>) -> Router<Arc<Accounts>> {
    let is_demo = accounts.demo.is_some();
    // Many strangers at once must not need all the memory. An account can have very long paths.
    let largest = if is_demo {
        demo::LONGEST_QUESTION
    } else {
        LIMIT
    };
    let limited = || DefaultBodyLimit::max(largest);
    let small = || DefaultBodyLimit::max(SMALL);
    let at = |path: &str| format!("{base}{path}");
    let mut router = Router::new()
        .route(&at("web/folder/{id}"), get(folder))
        .route(&at("web/folders"), get(folders))
        .route(&at("web/file/{id}"), get(file))
        .route(&at("web/upload"), post(upload))
        .route(&at("web/part"), post(part))
        .route(&at("web/part/end"), post(end_parts).layer(small()))
        .route(&at("web/create"), post(create).layer(limited()))
        .route(&at("web/move"), post(relocate).layer(limited()))
        .route(&at("web/delete"), post(delete).layer(limited()))
        .route(&at("web/versions/{id}"), get(versions))
        .route(&at("web/deleted"), get(deleted))
        .route(&at("web/recent"), get(recent))
        .route(&at("web/search"), get(search))
        .route(&at("web/restore"), post(restore).layer(limited()))
        .route(&at("web/undelete"), post(undelete).layer(limited()));
    if !is_demo {
        router = router
            .route(&at("web/login"), post(login))
            .route(&at("web/logout"), post(logout))
            .route(&at("web/devices"), get(devices))
            .route(&at("web/browsers"), get(browsers))
            .route(
                &at("web/browsers/out"),
                post(sign_out_browsers).layer(small()),
            )
            .route(
                &at("web/devices/out"),
                post(sign_out_devices).layer(small()),
            )
            .route(&at("web/password"), post(password).layer(small()))
            .route(&at("web/second-factor"), post(factor).layer(small()))
            .route(
                &at("web/second-factor/on"),
                post(turn_on_second_factor).layer(small()),
            )
            .route(
                &at("web/second-factor/codes"),
                post(renew_codes).layer(small()),
            )
            .route(
                &at("web/second-factor/off"),
                post(turn_off_second_factor).layer(small()),
            );
    }
    router = router
        .layer(from_fn(only_for_the_app))
        .route(base, get(page));
    if is_demo {
        router = router.layer(from_fn_with_state(accounts.clone(), limit_visitors));
    }
    // Without this, whoever mistypes an address of any page would get what a foreign page gets.
    router = router.fallback(|| async { StatusCode::NOT_FOUND });
    if !is_demo {
        router = router.merge(shares::routes());
    }
    let policy = app_policy(is_demo);
    for &(address, kind, content) in APP {
        let content = Bytes::from_static(content);
        router = router.route(&at(address), our_file(kind, &policy, content));
    }
    // Where the app was before, or where somebody may have forgotten the slash.
    let old: &[&str] = if is_demo {
        &["/demo"]
    } else {
        &["/app", "/app/"]
    };
    for address in old {
        let to = Redirect::temporary(base);
        router = router.route(address, get(move || async move { to }));
    }
    if is_demo {
        router = router.layer(map_response(hide_from_search));
    }
    router.layer(from_fn(protect))
}

pub fn app_policy(is_demo: bool) -> String {
    // Otherwise a page could put ours into a frame, to make its visitor click on what they do not see.
    let frames = if is_demo { "'self'" } else { "'none'" };
    format!("{APP_POLICY} {frames}")
}

// The demo is not forbidden here: who may not read it does not see its `noindex` either, and could list the address.
const ROBOTS: &str = "User-agent: *\nDisallow:\n\n\
    Sitemap: https://lagune.lucakammerer.de/sitemap.xml\n";

/// The website.
pub fn site() -> Router<Arc<Accounts>> {
    let mut router = Router::new();
    for &(address, kind, content) in SITE {
        let content = match str::from_utf8(content) {
            Ok(page) if kind == "text/html" => with_name(page).into(),
            _ => Bytes::from_static(content),
        };
        router = router.route(address, our_file(kind, SITE_POLICY, content));
    }
    router
        .route("/robots.txt", get(|| async { ROBOTS }))
        .layer(from_fn(protect))
}

// The address, the type and the bytes of every file of the app, `APP`, and of the website, `SITE`. The
// addresses of the first are after that of the app. See `build.rs`.
include!(concat!(env!("OUT_DIR"), "/files.rs"));

const PAGE: &str = include_str!("../../../web/index.html");

/// In place of `{{name}}` in our pages.
pub const NAME: &str = "Lagune";

pub fn with_name(page: &str) -> String {
    page.replace("{{name}}", NAME)
}

/// The browser asks every time whether it still has the newest one, because the address stays the same
/// after an update. `private` is for proxies: Cloudflare turns a mere `no-cache` into four hours, and then
/// a browser mixes old scripts with a new page.
fn our_file(kind: &'static str, policy: &str, content: Bytes) -> MethodRouter<Arc<Accounts>> {
    let tag = format!("\"{}\"", blake3::hash(&content));
    let policy = policy.to_owned();
    get(move |request: HeaderMap| async move {
        let known = request.get(header::IF_NONE_MATCH);
        // A proxy that compresses it puts something in front of the tag.
        let is_known = known.is_some_and(|it| it.to_str().is_ok_and(|it| it.contains(&tag)));
        let headers = [
            (header::CONTENT_TYPE, kind.into()),
            (header::CONTENT_SECURITY_POLICY, policy),
            (header::CACHE_CONTROL, "private, no-cache".into()),
            (header::ETAG, tag),
        ];
        if is_known {
            (StatusCode::NOT_MODIFIED, headers).into_response()
        } else {
            (headers, content).into_response()
        }
    })
}

/// What the page has with it, so that the first thing that anybody sees are the files.
#[derive(Default, Serialize)]
struct Start {
    demo: bool,
    /// Nothing from here on if nobody is signed in.
    account: Option<String>,
    root: Option<Folder>,
    folders: Option<Folders>,
    /// When a visitor of the demo has to begin anew.
    until: Option<i64>,
}

/// The page of the app. Any page can lead here, but no other one can read it. If a page of somebody else
/// does, the browser sends no cookie, so this looks as if nobody were signed in.
async fn page(State(accounts): Shared, headers: HeaderMap) -> Result<Response, Failure> {
    let is_demo = accounts.demo.is_some();
    let mut cookie = None;
    let mut start = Start::default();
    let token = match &accounts.demo {
        None => {
            let token = session(&headers);
            if let Some(token) = token {
                let same = accounts.clone();
                let account = aside(move || same.greet(&token)).await;
                start.account = unless_denied(account)?;
            }
            token.filter(|_| start.account.is_some())
        }
        Some(demo) => {
            let known = visitor(demo, &headers);
            let token = match known {
                Some(token) => token,
                None => {
                    let same = accounts.clone();
                    let new = aside(move || {
                        let demo = same.demo.as_ref().ok_or(Refusal::Denied)?;
                        Ok(demo.invite()?)
                    });
                    let new = new.await?;
                    let token = demo.visitor(new.as_bytes()).ok_or(Limit::Over)?;
                    let [name, rules] = cookie_rules(VISIT, is_here(&headers));
                    let life = demo.life();
                    cookie = Some(format!(
                        "{name}={new}; Path=/; {rules}; {VISIT_SITE}; Max-Age={life}"
                    ));
                    token
                }
            };
            start.demo = true;
            start.account = Some(demo::ACCOUNT.into());
            start.until = Some(demo.until(&token));
            Some(token)
        }
    };
    let mut page = None;
    if let Some(token) = token {
        let address = sign_ins::address(&headers);
        let write = move |_, server: &Server| {
            let start = Start {
                root: Some(list(server, FileId::ROOT)?),
                folders: Some(list_folders(server)?),
                account: start.account.clone(),
                ..start
            };
            write_page(&start, is_demo)
        };
        let size = |_, server: &Server| {
            let folders = list_folders(server)?.folders;
            let folders: usize = folders.iter().map(|it| size_of_entry(&it.name)).sum();
            Ok(folders + size_of_folder(server, FileId::ROOT)?)
        };
        let who = Who { token, address };
        let written = async {
            let size = with_files(accounts.clone(), token, None, size).await?;
            tell(accounts.clone(), who, None, for_browsers, Some(size), write).await
        };
        let written = written.await;
        if is_demo && matches!(written, Err(Error::Busy)) {
            return Ok(sorry(StatusCode::SERVICE_UNAVAILABLE));
        }
        page = unless_denied(written)?;
    }
    let page = match page {
        Some(page) => page,
        // Nobody is signed in, or not any more.
        None => write_page(&Start::default(), is_demo)?.into(),
    };
    let headers = [
        (header::CONTENT_TYPE, "text/html".into()),
        (header::CONTENT_SECURITY_POLICY, app_policy(is_demo)),
        (header::CACHE_CONTROL, "no-store".into()),
    ];
    let mut response = (headers, page).into_response();
    if let Some(cookie) = cookie {
        let cookie = HeaderValue::try_from(cookie).map_err(io::Error::other)?;
        response.headers_mut().append(header::SET_COOKIE, cookie);
    }
    if is_demo {
        // So the website can show the demo as it was left. Nobody else hears anything.
        let same = HeaderValue::from_static("same-origin");
        response.headers_mut().insert(header::REFERRER_POLICY, same);
    }
    Ok(response)
}

fn write_page(start: &Start, is_demo: bool) -> Result<Vec<u8>, Error> {
    let page = with_name(PAGE);
    let (before, after) = page.split_once("{{start}}").unwrap_or_default();
    let mut answer = Answer::new(is_demo);
    let mut write = || {
        answer.write_all(before.as_bytes())?;
        serde_json::to_writer(InPage(&mut answer), start)?;
        answer.write_all(after.as_bytes())
    };
    let written = write();
    answer.finish(written)
}

pub fn write_json(value: &impl Serialize, is_demo: bool) -> Result<Vec<u8>, Error> {
    let mut answer = Answer::new(is_demo);
    let written = serde_json::to_writer(&mut answer, value);
    answer.finish(written.map_err(io::Error::from))
}

/// Stops when it gets too long for the demo. How long it is would be known only when it is too late.
struct Answer {
    bytes: Vec<u8>,
    longest: usize,
}

impl Answer {
    fn new(is_demo: bool) -> Self {
        Self {
            bytes: Vec::new(),
            longest: if is_demo {
                demo::LONGEST_ANSWER
            } else {
                usize::MAX
            },
        }
    }

    fn finish(self, written: io::Result<()>) -> Result<Vec<u8>, Error> {
        match written {
            Ok(()) => Ok(self.bytes),
            Err(error) if error.kind() == ErrorKind::FileTooLarge => Err(Limit::Full.into()),
            Err(error) => Err(error.into()),
        }
    }
}

impl Write for Answer {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > self.longest - self.bytes.len() {
            return Err(ErrorKind::FileTooLarge.into());
        }
        self.bytes.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// JSON inside of a page. A name cannot end the element, whatever it is.
struct InPage<'a>(&'a mut Answer);

impl Write for InPage<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        for (number, part) in bytes.split(|byte| *byte == b'<').enumerate() {
            if number > 0 {
                self.0.write_all(b"\\u003c")?;
            }
            self.0.write_all(part)?;
        }
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn for_browsers(server: &Server) -> (Arc<Semaphore>, usize) {
    (server.lists.clone(), ANSWERS_OF_ONE)
}

/// [`tell`] for the app.
async fn tell_app<T: Serialize>(
    accounts: Arc<Accounts>,
    who: Who,
    places: Option<&'static Semaphore>,
    size: Option<usize>,
    work: impl Fn(i64, &Server) -> Result<T, Error> + Send + Sync + 'static,
) -> Result<Response, Failure> {
    let is_demo = accounts.demo.is_some();
    let write = move |device, server: &Server| write_json(&work(device, server)?, is_demo);
    let answer = tell(accounts, who, places, for_browsers, size, write);
    let kind = [(header::CONTENT_TYPE, "application/json")];
    Ok((kind, answer.await?).into_response())
}

/// Nothing if the reason is that nobody is signed in.
fn unless_denied<T>(result: Result<T, Error>) -> Result<Option<T>, Error> {
    match result {
        Err(Error::Refused(Refusal::Denied)) => Ok(None),
        result => result.map(Some),
    }
}

/// Instead of the page, so it is for people.
fn sorry(status: StatusCode) -> Response {
    let headers = [
        (header::CONTENT_TYPE, "text/plain; charset=utf-8"),
        (header::RETRY_AFTER, "600"),
    ];
    let text = "Gerade sehen sich zu viele die Demo an. Versuch es in ein paar Minuten noch einmal.\n\
                Too many people are trying the demo right now. Please try again in a few minutes.\n";
    (status, headers, text).into_response()
}

/// Around everything of the demo that is not only a file of ours.
async fn limit_visitors(State(accounts): Shared, request: Request, next: Next) -> Response {
    let address = sign_ins::address(request.headers());
    let place = accounts.demo.as_ref().map(|demo| demo.may_ask(address));
    match place {
        Some(None) => sorry(StatusCode::TOO_MANY_REQUESTS),
        // The place is given back at the end of this.
        _place => next.run(request).await,
    }
}

pub async fn hide_from_search(mut response: Response) -> Response {
    let noindex = HeaderValue::from_static("noindex");
    response.headers_mut().insert("x-robots-tag", noindex);
    response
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
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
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
        (header::REFERRER_POLICY, "no-referrer"),
    ] {
        headers
            .entry(name)
            .or_insert(HeaderValue::from_static(value));
    }
    response
}

/// The browser adds the cookie, whichever page asks. It also says which one that is, and no page can
/// change what it says.
pub async fn only_for_the_app(request: Request, next: Next) -> Response {
    if is_from_the_app(request.headers()) || is_link_here(&request) {
        next.run(request).await
    } else {
        StatusCode::FORBIDDEN.into_response()
    }
}

pub fn is_from_the_app(headers: &HeaderMap) -> bool {
    match headers.get("sec-fetch-site") {
        Some(from) => from == "same-origin",
        // Safari does not say it without TLS. What no other page can send there is as good.
        None => {
            is_here(headers) && (is_own_origin(headers) || headers.contains_key("lagune-account"))
        }
    }
}

/// Whether a browser asks on the computer of the server itself and without TLS. A page of somebody else
/// that leads there has another name.
pub fn is_here(headers: &HeaderMap) -> bool {
    let host = headers.get(header::HOST).and_then(|it| it.to_str().ok());
    let host = host.unwrap_or_default();
    let name = match host.rsplit_once(':') {
        Some((name, port)) if port.bytes().all(|it| it.is_ascii_digit()) => name,
        _ => host,
    };
    // A proxy may ask with this name for somebody far away.
    let proxies = ["x-forwarded-for", "x-forwarded-proto", "forwarded", "via"];
    ["localhost", "127.0.0.1", "[::1]"].contains(&name)
        && !proxies.iter().any(|it| headers.contains_key(*it))
}

/// Whether the browser says that a page of this very address asks, without TLS.
pub fn is_own_origin(headers: &HeaderMap) -> bool {
    let [origin, host] = [header::ORIGIN, header::HOST].map(|it| headers.get(it));
    let origin = origin.and_then(|it| it.as_bytes().strip_prefix(b"http://"));
    origin.is_some() && origin == host.map(|it| it.as_bytes())
}

/// A link to a file, from a browser that says nothing about where it is. It changes nothing, and if it is
/// on the page of another program on this computer, that one still cannot read the answer.
fn is_link_here(request: &Request) -> bool {
    let headers = request.headers();
    let says_nothing =
        !headers.contains_key("sec-fetch-site") && !headers.contains_key(header::ORIGIN);
    let is_file = request.uri().path().contains("/file/");
    is_here(headers) && says_nothing && is_file && request.method() == Method::GET
}

/// What the browser has sent in the cookies with these names, see [`SESSION`].
///
/// If it sends two with the same name, nobody knows which one is ours, and neither counts. Browsers never
/// have two that begin with `__Host-`. Of the others, another program on this computer could have set one,
/// and whoever took the first or the one that is valid would let that program choose whose files somebody
/// sees and adds to.
pub fn read_cookies<'a>(
    headers: &'a HeaderMap,
    names: &'static [&'static str; 2],
) -> impl Iterator<Item = &'a [u8]> {
    let names = if is_here(headers) {
        &names[..]
    } else {
        &names[1..]
    };
    names.iter().filter_map(move |name| {
        let cookies = headers.get_all(header::COOKIE).into_iter();
        let cookies = cookies.flat_map(|line| line.as_bytes().split(|&byte| byte == b';'));
        let mut values = cookies.filter_map(move |it| {
            it.trim_ascii()
                .strip_prefix(name.as_bytes())?
                .strip_prefix(b"=")
        });
        let value = values.next()?;
        values.all(|other| other == value).then_some(value)
    })
}

/// Which of the names, and how the browser has to treat it: no script can read it, and without TLS it is
/// sent only if `is_plain`.
pub fn cookie_rules(names: &[&'static str; 2], is_plain: bool) -> [&'static str; 2] {
    match is_plain {
        true => [names[0], "HttpOnly"],
        false => [names[1], "Secure; HttpOnly"],
    }
}

fn session(headers: &HeaderMap) -> Option<Token> {
    let mut tokens = read_cookies(headers, SESSION).filter_map(|it| Hash::from_hex(it).ok());
    tokens.next().map(Token::from)
}

fn visitor(demo: &Demo, headers: &HeaderMap) -> Option<Token> {
    read_cookies(headers, VISIT).find_map(|it| demo.visitor(it))
}

#[derive(Deserialize)]
struct Login {
    name: String,
    password: String,
    /// The app asks its user for one only after [`Error::CodeNeeded`].
    code: Option<String>,
    /// What its user sees in the list of devices.
    device: String,
    /// Whether the browser keeps the cookie when it is closed.
    #[serde(default)]
    stays: bool,
}

/// The body of a request, unless it takes too long. A form cannot send this: it has another type.
pub async fn json<T: DeserializeOwned>(request: Request) -> Result<T, Response> {
    match timeout(PATIENCE, Json::from_request(request, &())).await {
        Ok(Ok(Json(value))) => Ok(value),
        Ok(Err(wrong)) => Err(wrong.into_response()),
        Err(_) => Err(StatusCode::REQUEST_TIMEOUT.into_response()),
    }
}

async fn login(State(accounts): Shared, request: Request) -> Result<Response, Failure> {
    // The origin is that of the page, whatever a proxy makes of the name of this computer.
    let is_plain = is_here(request.headers()) && is_own_origin(request.headers());
    let [name, rules] = cookie_rules(SESSION, is_plain);
    let (parts, body) = request.into_parts();
    let extensions = parts.extensions.clone();
    let body = match read_login(body).await {
        Ok(body) => Body::from(body),
        Err(wrong) => return Ok(wrong),
    };
    let login: Login = match json(Request::from_parts(parts, body)).await {
        Ok(login) => login,
        Err(wrong) => return Ok(wrong),
    };
    let life = if login.stays { LIFE } else { "" };
    let turn = turn_to_hash().await?;
    let token = aside(move || {
        let _turn = turn;
        let code = login.code.as_deref();
        let token = accounts.add(&login.name, &login.password, code, &login.device, true);
        sign_ins::note(&accounts, &login.name, &login.device, &extensions, &token);
        token
    })
    .await?;
    let token = Hash::from_bytes(token);
    let cookie = format!("{name}={token}; Path=/; {rules}; {SESSION_SITE}{life}");
    Ok([(header::SET_COOKIE, cookie)].into_response())
}

async fn logout(
    State(accounts): Shared,
    headers: HeaderMap,
    Session(who): Session,
) -> Result<Response, Failure> {
    let token = who.token;
    aside(move || accounts.revoke(&token, accounts.find(&token)?.0)).await?;
    let mut response = StatusCode::OK.into_response();
    // The browser may still have one from another address of this computer.
    for is_plain in [false, true] {
        let [name, rules] = cookie_rules(SESSION, is_plain);
        let cookies = headers.get_all(header::COOKIE).into_iter();
        if cookies
            .filter_map(|it| it.to_str().ok())
            .any(|it| it.contains(name))
        {
            let cookie = format!("{name}=; Path=/; {rules}; {SESSION_SITE}; Max-Age=0");
            let cookie = HeaderValue::try_from(cookie).map_err(io::Error::other)?;
            response.headers_mut().append(header::SET_COOKIE, cookie);
        }
    }
    Ok(response)
}

#[derive(Serialize)]
struct Browsers {
    browsers: Vec<Browser>,
}

#[derive(Serialize)]
struct Browser {
    /// As text, because the numbers of a script are not as exact.
    id: String,
    name: String,
    seen: Option<i64>,
    current: bool,
}

async fn browsers(
    State(accounts): Shared,
    Session(who): Session,
) -> Result<Json<Browsers>, Failure> {
    let browsers = aside(move || accounts.browsers(&who.token)).await?;
    let browsers = browsers.into_iter().map(|browser| Browser {
        id: browser.device.to_string(),
        name: browser.name,
        seen: browser.time,
        current: browser.is_current,
    });
    Ok(Json(Browsers {
        browsers: browsers.collect(),
    }))
}

/// One of the lists, or all others in it.
#[derive(Deserialize)]
struct Out {
    password: String,
    id: Option<String>,
    #[serde(default)]
    others: bool,
}

async fn sign_out_browsers(
    State(accounts): Shared,
    Ask(who, out): Ask<Out>,
) -> Result<Response, Failure> {
    sign_out(accounts, who, out, true).await
}

async fn sign_out_devices(
    State(accounts): Shared,
    Ask(who, out): Ask<Out>,
) -> Result<Response, Failure> {
    sign_out(accounts, who, out, false).await
}

async fn sign_out(
    accounts: Arc<Accounts>,
    who: Who,
    out: Out,
    is_browser: bool,
) -> Result<Response, Failure> {
    let one = match out.id {
        // What is no number is not in the list, and what is not there is signed out already.
        Some(id) => match id.parse() {
            Ok(id) => Some(id),
            Err(_) => return Ok(StatusCode::OK.into_response()),
        },
        None if out.others => None,
        None => return Ok(StatusCode::BAD_REQUEST.into_response()),
    };
    let turn = turn_to_hash().await?;
    let is_out = aside(move || {
        let kind = Some(is_browser);
        accounts.sign_out(&who.token, &out.password, kind, one, turn)
    });
    Ok(done_or_wrong_password(is_out.await?))
}

fn done_or_wrong_password(is_done: bool) -> Response {
    match is_done {
        true => StatusCode::OK.into_response(),
        false => why(StatusCode::FORBIDDEN, "password"),
    }
}

fn json_or_wrong_password(answer: Option<impl Serialize>) -> Response {
    match answer {
        Some(answer) => Json(answer).into_response(),
        None => done_or_wrong_password(false),
    }
}

#[derive(Deserialize)]
struct Password {
    old: String,
    /// As in [`Login`].
    code: Option<String>,
    new: String,
    /// Whether to sign out all devices that sync too.
    #[serde(default)]
    devices: bool,
}

/// Does `work` for whoever has this `token`, when it is their turn. A code may be needed for it, and the log
/// has to say if it was wrong. For `done` see [`sign_ins::note_change`].
async fn with_password<T: Send + 'static>(
    accounts: Arc<Accounts>,
    token: Token,
    extensions: Extensions,
    done: Option<&'static str>,
    work: impl FnOnce(&Accounts) -> Result<Option<T>, Error> + Send + 'static,
) -> Result<Option<T>, Failure> {
    let work = move || {
        let name = accounts.name(&token)?;
        let result = work(&accounts);
        sign_ins::note_change(&accounts, &name, done, &extensions, &result);
        result
    };
    Ok(aside(work).await?)
}

async fn password(
    State(accounts): Shared,
    extensions: Extensions,
    Ask(who, ask): Ask<Password>,
) -> Result<Response, Failure> {
    if ask.new.chars().count() < SHORTEST_PASSWORD {
        return Ok(why(StatusCode::BAD_REQUEST, "short"));
    }
    let turn = turn_to_hash().await?;
    let work = move |accounts: &Accounts| {
        let code = ask.code.as_deref();
        let is_changed =
            accounts.change_password(&who.token, &ask.old, code, &ask.new, ask.devices, turn)?;
        Ok(is_changed.then_some(()))
    };
    let changed = with_password(accounts, who.token, extensions, None, work).await?;
    Ok(done_or_wrong_password(changed.is_some()))
}

/// What everything about the second factor needs.
#[derive(Deserialize)]
struct Factor {
    password: String,
    /// As in [`Login`].
    code: Option<String>,
}

/// Not a `GET` with only the cookie: whoever has taken that must not learn whether there is one.
async fn factor(State(accounts): Shared, Ask(who, ask): Ask<Factor>) -> Result<Response, Failure> {
    let turn = turn_to_hash().await?;
    let work = move || accounts.second_factor(&who.token, &ask.password, turn);
    Ok(json_or_wrong_password(aside(work).await?))
}

#[derive(Deserialize)]
struct NewFactor {
    password: String,
    key: String,
    code: String,
}

/// Those for an emergency.
#[derive(Serialize)]
struct Codes {
    codes: Vec<String>,
}

async fn turn_on_second_factor(
    State(accounts): Shared,
    extensions: Extensions,
    Ask(who, ask): Ask<NewFactor>,
) -> Result<Response, Failure> {
    let turn = turn_to_hash().await?;
    let work = move |accounts: &Accounts| {
        accounts.turn_on_second_factor(&who.token, &ask.password, &ask.key, &ask.code, turn)
    };
    let done = Some("second factor turned on");
    let codes = with_password(accounts, who.token, extensions, done, work).await?;
    Ok(json_or_wrong_password(codes.map(|codes| Codes { codes })))
}

async fn renew_codes(
    State(accounts): Shared,
    extensions: Extensions,
    Ask(who, ask): Ask<Factor>,
) -> Result<Response, Failure> {
    let turn = turn_to_hash().await?;
    let work = move |accounts: &Accounts| {
        accounts.renew_codes(&who.token, &ask.password, ask.code.as_deref(), turn)
    };
    let codes = with_password(accounts, who.token, extensions, None, work).await?;
    Ok(json_or_wrong_password(codes.map(|codes| Codes { codes })))
}

async fn turn_off_second_factor(
    State(accounts): Shared,
    extensions: Extensions,
    Ask(who, ask): Ask<Factor>,
) -> Result<Response, Failure> {
    let turn = turn_to_hash().await?;
    let work = move |accounts: &Accounts| {
        accounts.turn_off_second_factor(&who.token, &ask.password, ask.code.as_deref(), turn)
    };
    let done = Some("second factor turned off");
    let done = with_password(accounts, who.token, extensions, done, work).await?;
    Ok(done_or_wrong_password(done.is_some()))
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
pub struct Entry {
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
pub const LONGEST_PATH: usize = 4096;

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
            path: whole_or_cut((path, is_whole)),
            cut: !is_whole,
        })
    }
}

/// For [`history::path`].
pub fn whole_or_cut((path, is_whole): (String, bool)) -> String {
    if is_whole {
        path
    } else {
        format!("…/{path}")
    }
}

impl Entry {
    /// As it was when the journal had `seen` entries.
    pub fn new(database: &Connection, seen: i64, id: FileId, node: &Node) -> Result<Self, Error> {
        let Detail { size, time, .. } = history::last_change(database, id, seen)?;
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
    Session(who): Session,
    Path(id): Path<String>,
) -> Result<Response, Failure> {
    let same = id.clone();
    let size = move |_, server: &Server| size_of_folder(server, parse(&same)?);
    let size = with_files(accounts.clone(), who.token, None, size).await?;
    let work = move |_, server: &Server| list(server, parse(&id)?);
    tell_app(accounts, who, None, Some(size), work).await
}

/// What it takes to have something in a list, in bytes, and never too little. The name is there twice for a
/// moment. In JSON, and in a page, some characters are longer.
fn size_of_entry(name: &str) -> usize {
    let bytes = name.bytes().map(|byte| match byte {
        b'"' | b'\\' => 3,
        ..b' ' | b'<' => 7,
        _ => 2,
    });
    500 + bytes.sum::<usize>()
}

/// The same for all that is in `folder`, with `above` for the way to it.
pub fn size_of_list<'a>(
    tree: &'a Tree,
    folder: FileId,
    above: impl Iterator<Item = &'a Node>,
) -> usize {
    let nodes = tree.children(folder).map(|(_, node)| node).chain(above);
    nodes.map(|node| size_of_entry(&node.name)).sum()
}

/// What [`list`] needs.
fn size_of_folder(server: &Server, id: FileId) -> Result<usize, Error> {
    let (tree, _) = server.look()?;
    let above = iter::successors(tree.get(id), |node| tree.get(node.parent));
    Ok(size_of_list(&tree, id, above))
}

fn list(server: &Server, id: FileId) -> Result<Folder, Error> {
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
    drop(database);
    Ok(Folder {
        path,
        entries: entries_of(server, end.seen, &tree, id)?,
        seen: write_seen(end),
    })
}

/// What is in a folder of `tree`, which is how everything was when the journal had `seen` entries. Others
/// get their turn at the details in between, however much there is in it.
pub fn entries_of(
    server: &Server,
    seen: i64,
    tree: &Tree,
    folder: FileId,
) -> Result<Vec<Entry>, Error> {
    let mut left = COUNTED;
    let entries = tree.children(folder).map(|(id, node)| {
        let mut entry = Entry::new(&lock(&server.details), seen, id, node)?;
        if entry.folder {
            entry.files = count_files(tree, id, &mut left);
        }
        Ok(entry)
    });
    entries.collect()
}

/// How many folders the side bar can have.
const MOST_FOLDERS: usize = 1_000;

#[derive(Serialize)]
struct Folders {
    folders: Vec<Place>,
    /// Whether there are more.
    cut: bool,
}

async fn folders(State(accounts): Shared, Session(who): Session) -> Result<Response, Failure> {
    let work = |_, server: &Server| list_folders(server);
    tell_app(accounts, who, None, Some(0), work).await
}

/// Those that are the nearest to the root come first.
fn list_folders(server: &Server) -> Result<Folders, Error> {
    let (tree, _) = server.look()?;
    let (mut ids, mut looked_into) = (vec![FileId::ROOT], 0);
    // One more than there can be in the list, so that it is known whether there are more.
    while let Some(&parent) = ids.get(looked_into)
        && ids.len() <= MOST_FOLDERS + 1
    {
        let children = tree.children(parent);
        let folders = children.filter(|(_, node)| node.kind == Kind::Folder);
        ids.extend(folders.map(|(id, _)| id));
        looked_into += 1;
    }
    let folders = ids.iter().skip(1).filter_map(|&id| {
        let node = tree.get(id)?;
        Some(Place {
            id: write_id(id),
            parent: write_id(node.parent),
            name: node.name.clone(),
        })
    });
    Ok(Folders {
        folders: folders.take(MOST_FOLDERS).collect(),
        cut: ids.len() > MOST_FOLDERS + 1,
    })
}

#[derive(Deserialize)]
struct Wanted {
    /// The current one if this is not there.
    version: Option<i64>,
}

/// See [`Accounts::downloads`].
pub const DOWNLOADS: usize = 64;

/// So that one account cannot keep all of [`DOWNLOADS`].
pub const DOWNLOADS_OF_ONE: usize = 16;

/// If a chunk is damaged, the answer breaks off, so the browser never takes it for the whole file.
async fn file(
    State(accounts): Shared,
    Session(who): Session,
    protocol: Version,
    Path(id): Path<String>,
    Query(Wanted { version }): Query<Wanted>,
) -> Result<Response, Failure> {
    // In HTTP/1.0, only the end of the connection says where a file ends, so half of one looks like a
    // whole one. Some proxies ask like this.
    if protocol < Version::HTTP_11 {
        return Ok(StatusCode::HTTP_VERSION_NOT_SUPPORTED.into_response());
    }
    let token = who.token;
    let same = accounts.clone();
    let (_, server) = aside(move || same.enter(&token)).await?;
    let find = with_files(accounts.clone(), token, None, move |_, server| {
        let id = parse(&id)?;
        let content = match version {
            // It says which file it is of. That can be another one, which was at the same path before.
            Some(version) => history::content(&lock(&server.details), version)?,
            None => match server.look()?.0.get(id).map(|node| node.kind) {
                Some(Kind::File(content)) => Some(content),
                _ => None,
            },
        };
        let content = content.ok_or_else(not_found)?;
        match server.chunks(content)? {
            Some(chunks) => Ok((chunks, server.size(content)?)),
            // An old one may be gone.
            None if version.is_some() => Err(not_found()),
            None => Err(io::Error::other("the journal has no chunks for it").into()),
        }
    });
    let (chunks, size) = find.await?;
    // Nobody can say when one of the others ends: the user may have paused them.
    let place = match &accounts.demo {
        Some(demo) => {
            demo.place_for_download(&who, size.unwrap_or(u64::MAX))
                .await
        }
        None => {
            // In this order for the same reason as in `wait_for_place`.
            let places = [server.downloads.clone(), accounts.downloads.clone()];
            Reserved::take(places, 1, PATIENCE).await
        }
    };
    // This also notices if somebody has locked out the browser since the last one.
    let read = move |hash| {
        let read = move |_, server: &Server| Ok(server.store.get(&hash)?);
        with_files(accounts.clone(), token, None, read)
    };
    Ok(send_file(chunks, place.ok_or(Error::Busy)?, read))
}

/// `place` is taken until all of it is sent.
pub fn send_file<R>(
    chunks: Vec<Hash>,
    place: Reserved,
    mut read: impl FnMut(Hash) -> R + Send + 'static,
) -> Response
where
    R: Future<Output = Result<Vec<u8>, Error>> + Send + 'static,
{
    let place = Arc::new(place);
    let chunks = stream::iter(chunks).then(move |hash| {
        let place = place.clone();
        let chunk = read(hash);
        async move {
            match chunk.await {
                Ok(chunk) => Ok(within(&place, chunk)),
                Err(error) => Err(io::Error::other(format!("{error:?}"))),
            }
        }
    });
    // Never the real type: only the app decides what is shown, and how.
    let headers = [
        (header::CONTENT_TYPE, "application/octet-stream"),
        (header::CONTENT_DISPOSITION, "attachment"),
    ];
    (headers, Body::from_stream(chunks)).into_response()
}

/// Where something new goes, or where a folder is. For an upload this is in a header, as JSON that is
/// only ASCII. In the address, the name would be in the logs of the proxy.
#[derive(Deserialize, Serialize)]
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

/// See [`Accounts::uploads`].
pub const UPLOADS: usize = 64;

/// So that one account cannot keep all of [`UPLOADS`].
pub const UPLOADS_OF_ONE: usize = 16;

/// Then the browser is gone, and its place is for the next one. As long as something arrives, an
/// upload may take as long as it needs.
const SILENCE: Duration = Duration::from_secs(30);

/// One of the parts in which the app sends a large file, see [`crate::uploads`].
#[derive(Deserialize)]
struct Part {
    /// New and random, the same for all of them.
    upload: String,
    /// How many bytes of the file come before it.
    start: u64,
    /// That of the whole file.
    size: u64,
}

#[derive(Serialize)]
struct Arrived {
    /// Where the next part has to begin. At the end of the file, that is where it should be.
    arrived: u64,
}

/// What the browser has stopped.
#[derive(Deserialize)]
struct Stopped {
    upload: String,
}

/// A whole file in one request.
async fn upload(
    State(accounts): Shared,
    session: Result<Session, Response>,
    headers: HeaderMap,
    body: Body,
) -> Result<Response, Failure> {
    receive(accounts, session, headers, body, false).await
}

/// Not the same address as for a whole file: a server that knows no parts would take the first one for all.
/// Without a body, this only asks where the next one begins.
async fn part(
    State(accounts): Shared,
    session: Result<Session, Response>,
    headers: HeaderMap,
    body: Body,
) -> Result<Response, Failure> {
    receive(accounts, session, headers, body, true).await
}

async fn end_parts(
    State(accounts): Shared,
    Ask(who, Stopped { upload }): Ask<Stopped>,
) -> Result<(), Failure> {
    let work = move |device, server: &Server| {
        server.forget_uploads(device, Some(parse(&upload)?.0));
        Ok(())
    };
    Ok(with_files(accounts, who.token, None, work).await?)
}

async fn receive(
    accounts: Arc<Accounts>,
    session: Result<Session, Response>,
    headers: HeaderMap,
    body: Body,
    is_part: bool,
) -> Result<Response, Failure> {
    let who = match session {
        Ok(Session(who)) => who,
        Err(refused) => {
            read_the_rest(body);
            return Ok(refused);
        }
    };
    let part: Option<Part> = read_header(&headers, "lagune-part").filter(|_| is_part);
    let place: Option<Uploaded> =
        read_header(&headers, "lagune-file").filter(|_| is_part == part.is_some());
    let Some(place) = place else {
        return Ok(StatusCode::BAD_REQUEST.into_response());
    };
    if let Uploaded::New(place) = &place {
        check_len(&place.name)?;
    }
    let name = part.as_ref().map(|part| parse(&part.upload)).transpose()?;
    let token = who.token;
    let same = accounts.clone();
    let (device, server) = aside(move || same.enter(&token)).await?;
    let len = headers.get(header::CONTENT_LENGTH);
    let len: Option<u64> = len.and_then(|len| len.to_str().ok()?.parse().ok());
    let size = part.as_ref().map_or(len, |part| Some(part.size));
    // This waits for the journal, so it needs a place as any other question.
    let work = move |_, server: &Server| {
        foresee(server, &place, size.map(u64::cast_signed))?;
        if !is_part {
            // Whoever only waits for their turn must not have the space already.
            drop(server.begin(size)?);
        }
        Ok(place)
    };
    let foreseen = with_files(accounts.clone(), token, None, work);
    let place = match foreseen.await {
        Ok(place) => place,
        Err(error) => {
            read_the_rest(body);
            return Err(error.into());
        }
    };
    let reserved = match &accounts.demo {
        Some(demo) => demo.place_for_upload(&who, len).await,
        None => {
            // In this order for the same reason as in `wait_for_place`. They wait as long as they have to.
            let places = [server.uploads.clone(), accounts.uploads.clone()];
            Reserved::take(places, 1, Duration::MAX).await
        }
    };
    let Some(reserved) = reserved else {
        read_the_rest(body);
        return Err(Error::from(Limit::Busy).into());
    };
    let end = accounts.demo.as_ref().map(Demo::end_of_upload);
    let arrived = aside(move || {
        let _reserved = reserved;
        let result = server.upload(device, name.map(|name| name.0), |file| {
            // One that comes twice, late or too early changes nothing.
            let is_next = part.is_none_or(|part| !file.is_done && part.start == file.arrived);
            if !is_next || len == Some(0) {
                read_the_rest(body);
            } else if let Err(error) = server.make_room_for(file, size) {
                read_the_rest(body);
                return Err(error);
            } else {
                let mut body = Upload::new(body, end);
                // Otherwise a browser that was locked out could go on until the disk is full.
                let check = || accounts.find(&token).map(drop);
                let received = server.receive(file, &mut body, size, check);
                if received.is_err() {
                    read_the_rest(Body::from_stream(body.body));
                }
                let received = received?;
                if !is_part {
                    // Nobody goes on with this one.
                    received?;
                }
            }
            if !file.is_done && size.is_none_or(|size| size == file.arrived) {
                put_in_place(&server, device, &place, file)?;
            }
            Ok(file.arrived)
        });
        // As in `with_files`. The files of a visitor may be gone, which looks like another error.
        if let Err(error) = accounts.find(&token) {
            // It may have begun after the others of this browser were forgotten.
            server.forget_uploads(device, None);
            return Err(error);
        }
        result
    })
    .await?;
    Ok(match is_part {
        true => Json(Arrived { arrived }).into_response(),
        false => StatusCode::OK.into_response(),
    })
}

/// All of the file has arrived.
fn put_in_place(
    server: &Server,
    device: i64,
    place: &Uploaded,
    file: &mut Partial,
) -> Result<(), Error> {
    // What is left of it is for the journal.
    file.sending.reserved = None;
    let content = Content(file.hasher.finalize().into());
    let chunks = file.chunks.clone();
    match place {
        Uploaded::New(place) => {
            let op = place.create(Kind::File(content))?;
            server.create(device, op, chunks)?;
        }
        Uploaded::Version(Seen { id, seen }) => {
            server.replace(device, parse(id)?, parse_seen(seen)?, content, chunks)?;
        }
    }
    file.finish();
    Ok(())
}

/// JSON that is only ASCII.
fn read_header<T: DeserializeOwned>(headers: &HeaderMap, name: &str) -> Option<T> {
    serde_json::from_slice(headers.get(name)?.as_bytes()).ok()
}

/// Some browsers only look at an answer after all is sent, and lose it if the server hangs up.
fn read_the_rest(body: Body) {
    tokio::spawn(network::read_the_rest(body));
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

async fn create(State(accounts): Shared, Ask(who, place): Ask<Place>) -> Result<(), Failure> {
    check_len(&place.name)?;
    let work = move |device, server: &Server| {
        let op = place.create(Kind::Folder)?;
        server.create(device, op, Vec::new())
    };
    Ok(with_files(accounts, who.token, None, work).await?)
}

#[derive(Deserialize)]
struct Move {
    #[serde(flatten)]
    place: Place,
    seen: String,
}

async fn relocate(State(accounts): Shared, Ask(who, ask): Ask<Move>) -> Result<(), Failure> {
    let Place { id, parent, name } = ask.place;
    check_len(&name)?;
    let work = move |device, server: &Server| {
        let (id, parent, seen) = (parse(&id)?, parse(&parent)?, parse_seen(&ask.seen)?);
        server.relocate(device, id, parent, name, seen)
    };
    Ok(with_files(accounts, who.token, None, work).await?)
}

#[derive(Serialize)]
struct Deletion {
    /// The browser gives it back with [`Undelete`].
    deletion: String,
}

async fn delete(
    State(accounts): Shared,
    Ask(who, ask): Ask<Seen>,
) -> Result<Json<Deletion>, Failure> {
    let work = move |device, server: &Server| {
        let deletion = server.delete(device, parse(&ask.id)?, parse_seen(&ask.seen)?)?;
        Ok(Deletion {
            deletion: write_seen(deletion),
        })
    };
    Ok(Json(with_files(accounts, who.token, None, work).await?))
}

/// Without what the browser has seen: nothing is replaced, and the deletion says itself where it is.
#[derive(Deserialize)]
struct Undelete {
    deletion: String,
    parent: Option<String>,
    name: Option<String>,
}

#[derive(Serialize)]
struct Undeleted {
    id: String,
    parent: String,
    name: String,
    path: String,
    files: usize,
    made: usize,
}

async fn undelete(
    State(accounts): Shared,
    Ask(who, ask): Ask<Undelete>,
) -> Result<Json<Undeleted>, Failure> {
    let (same, token) = (accounts.clone(), who.token);
    let (_, server) = aside(move || same.enter(&token)).await?;
    let turn = server.turn.clone().acquire_owned().await;
    let work = move |device, server: &Server| {
        let _turn = turn;
        let parent = ask.parent.as_deref().map(parse).transpose()?;
        let name = ask.name.as_deref();
        name.map_or(Ok(()), check_len)?;
        let deletion = parse_seen(&ask.deletion)?;
        let trash::Undeleted {
            tree,
            id,
            files,
            made,
        } = server.undelete(device, deletion, parent, name)?;
        let node = tree.get(id).ok_or_else(not_found)?;
        Ok(Undeleted {
            id: write_id(id),
            parent: write_id(node.parent),
            name: node.name.clone(),
            path: whole_or_cut(history::path(&tree, id, LONGEST_PATH)),
            files,
            made,
        })
    };
    // It reads the journal, like the list of what is gone, and needs as much. But never twice, see `tell`.
    Ok(Json(with_files(accounts, token, Some(&LISTS), work).await?))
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
    Session(who): Session,
    Path(id): Path<String>,
) -> Result<Response, Failure> {
    let same = accounts.clone();
    let work = move |_, server: &Server| {
        let id = parse(&id)?;
        // Before the versions: nobody has seen what comes in between, even if it is in the list.
        let (tree, end) = server.look()?;
        if tree.get(id).is_none_or(|node| node.kind == Kind::Folder) {
            return Err(not_found());
        }
        let path = tree.names(id).join("/");
        let names = names_of_devices(&same, &who.token)?;
        let mut versions: Vec<OldVersion> = Vec::new();
        let mut known = HashMap::new();
        for version in server.versions(&path)? {
            let detail = history::of_entry(&lock(&server.details), version.number)?;
            // Before a deletion that was undone and after it, it is the same one.
            if let Some(&same) = known.get(&detail.entry) {
                let same: &mut OldVersion = &mut versions[same];
                same.current |= version.is_current;
                continue;
            }
            known.insert(detail.entry, versions.len());
            versions.push(OldVersion {
                version: version.number,
                size: detail.size,
                changed: detail.time,
                device: names.get(&detail.device).cloned(),
                current: version.is_current,
            });
        }
        Ok(Versions {
            seen: write_seen(end),
            path,
            versions,
        })
    };
    tell_app(accounts, who, Some(&LISTS), None, work).await
}

#[derive(Serialize)]
struct DeletedFiles {
    /// As in [`Folder`].
    seen: String,
    files: Vec<DeletedFile>,
    /// Those that can come back whole, see [`Undelete`].
    folders: Vec<DeletedFolder>,
    /// How many are not in the list, because it would be too long with them, see [`trash::deletions`].
    #[serde(skip_serializing_if = "Option::is_none")]
    left_out: Option<usize>,
}

#[derive(Serialize)]
struct DeletedFile {
    /// Its own, so that it can come back alone, see [`Undelete`].
    deletion: String,
    path: String,
    version: i64,
    size: Option<i64>,
    /// When it was deleted, and by which device.
    changed: Option<i64>,
    device: Option<String>,
    /// The one it went with, in [`DeletedFiles::folders`].
    #[serde(skip_serializing_if = "Option::is_none")]
    folder: Option<usize>,
}

#[derive(Serialize)]
struct DeletedFolder {
    deletion: String,
    path: String,
    /// How many went with it, and how large they are together.
    files: usize,
    size: Option<i64>,
    changed: Option<i64>,
    device: Option<String>,
}

async fn deleted(State(accounts): Shared, Session(who): Session) -> Result<Response, Failure> {
    let same = accounts.clone();
    let longest = match accounts.demo {
        Some(_) => demo::LONGEST_PATH,
        None => LONGEST_PATH,
    };
    let work = move |_, server: &Server| {
        let names = names_of_devices(&same, &who.token)?;
        let ago = |age: u64| history::seconds().saturating_sub_unsigned(age);
        let mut files = Vec::new();
        // In this order for the same reason as in `versions`.
        let (_, end) = server.look()?;
        let read = |database: &_| trash::deletions(database, longest);
        let deletions = server.read_history(read)?;
        for (file, deletion, folder) in deletions.files {
            files.push(DeletedFile {
                deletion: write_seen(deletion),
                size: history::of_entry(&lock(&server.details), file.version)?.size,
                path: file.path,
                version: file.version,
                changed: file.age.map(ago),
                device: names.get(&file.device).cloned(),
                folder,
            });
        }
        let folders = deletions.folders.into_iter().map(|folder| DeletedFolder {
            deletion: write_seen(folder.deletion),
            path: folder.path,
            files: folder.files,
            size: folder.size,
            changed: folder.age.map(ago),
            device: names.get(&folder.device).cloned(),
        });
        let left_out = deletions.left_out;
        Ok(DeletedFiles {
            seen: write_seen(end),
            files,
            folders: folders.collect(),
            left_out: (left_out > 0).then_some(left_out),
        })
    };
    tell_app(accounts, who, Some(&LISTS), None, work).await
}

/// How many files a list from everywhere has at most.
const LONGEST_LIST: usize = 50;

#[derive(Serialize)]
struct Recent {
    files: Vec<Found>,
}

async fn recent(State(accounts): Shared, Session(who): Session) -> Result<Response, Failure> {
    let work = |_, server: &Server| {
        let (tree, end) = server.look()?;
        // Among many deleted files it may have to look far back.
        let database = lock(&server.history);
        let ids = history::recent(&database, &tree, end.seen, LONGEST_LIST)?;
        let found = |id| Found::new(&database, end.seen, &tree, id);
        Ok(Recent {
            files: ids.into_iter().map(found).collect::<Result<_, _>>()?,
        })
    };
    tell_app(accounts, who, Some(&LISTS), Some(0), work).await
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
    Session(who): Session,
    Query(Search { q }): Query<Search>,
) -> Result<Response, Failure> {
    let work = move |_, server: &Server| {
        let text = fold(&q);
        let (tree, end) = server.look()?;
        let mut matches = Vec::new();
        for (id, node) in tree.iter().filter(|_| !text.is_empty()) {
            let name = fold(&node.name);
            if let Some(place) = name.find(&text) {
                matches.push((place > 0, name, id));
            }
            // Nearly all of them can match.
            if matches.len() > 20 * LONGEST_LIST {
                matches.sort_unstable();
                matches.truncate(LONGEST_LIST);
            }
        }
        matches.sort_unstable();
        matches.truncate(LONGEST_LIST);
        let database = lock(&server.details);
        let found = |(_, _, id)| Found::new(&database, end.seen, &tree, id);
        Ok(Results {
            found: matches.into_iter().map(found).collect::<Result<_, _>>()?,
        })
    };
    tell_app(accounts, who, Some(&LISTS), Some(0), work).await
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
    /// As for a [`Browser`].
    id: String,
    name: String,
    seen: Option<i64>,
    /// `false` if it has not even heard of the newest state. Otherwise nobody here knows: it says what it
    /// has heard of, and not whether the files are on its disk already.
    current: Option<bool>,
}

async fn devices(State(accounts): Shared, Session(who): Session) -> Result<Response, Failure> {
    let same = accounts.clone();
    let work = move |_, server: &Server| {
        // In this order, or a device could look late that has heard of something newer.
        let (_, end) = server.look()?;
        let devices = same.known(&who.token, Some(false))?.into_iter();
        let devices = devices.map(|device| Device {
            id: device.device.to_string(),
            name: device.name,
            seen: device.time,
            current: device
                .cursor
                .and_then(|cursor| (cursor.seen < end.seen).then_some(false)),
        });
        Ok(Devices {
            devices: devices.collect(),
        })
    };
    tell_app(accounts, who, None, Some(0), work).await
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
    Ask(who, ask): Ask<Restore>,
) -> Result<Json<Restored>, Failure> {
    // It verifies a file too.
    let restored = with_files(accounts, who.token, Some(&HALF), move |device, server| {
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
    /// When it has to be done, if there is a limit.
    end: Option<Instant>,
}

impl Upload {
    fn new(body: Body, end: Option<Instant>) -> Self {
        Self {
            body: body.into_data_stream(),
            arrived: Bytes::new(),
            runtime: Handle::current(),
            end,
        }
    }
}

impl Read for Upload {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        while self.arrived.is_empty() {
            let left = self
                .end
                .map(|end| end.saturating_duration_since(Instant::now()));
            let next = timeout(
                left.map_or(SILENCE, |left| left.min(SILENCE)),
                self.body.next(),
            );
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

pub fn write_id(id: FileId) -> String {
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

pub fn parse(id: &str) -> Result<FileId, Error> {
    let id = u128::from_str_radix(id, 16);
    id.map(FileId).map_err(|_| not_found())
}

pub fn not_found() -> Error {
    Refusal::Op(engine::Error::NotFound).into()
}

/// The token from the cookie. The routes of the devices do not look at cookies, and these here look
/// at nothing else.
pub struct Session(pub Who);

impl FromRequestParts<Arc<Accounts>> for Session {
    type Rejection = Response;

    async fn from_request_parts(
        parts: &mut Parts,
        accounts: &Arc<Accounts>,
    ) -> Result<Self, Response> {
        let refuse = |error: Error| Failure(error).into_response();
        let address = sign_ins::address(&parts.headers);
        let (token, name, account, device) = match &accounts.demo {
            Some(demo) => {
                let token = visitor(demo, &parts.headers);
                let token = token.ok_or_else(|| refuse(Limit::Over.into()))?;
                (token, demo::ACCOUNT.into(), format!("{address:?}"), 0)
            }
            None => {
                let token = session(&parts.headers);
                let token = token.ok_or_else(|| refuse(Refusal::Denied.into()))?;
                let accounts = accounts.clone();
                let known = aside(move || {
                    let name = accounts.greet(&token)?;
                    Ok((name, accounts.find(&token)?))
                });
                let (name, (device, account)) = known.await.map_err(refuse)?;
                (token, name, account, device)
            }
        };
        // All windows of a browser have one cookie. If somebody else signs in with one of them, the others
        // still show the files of the first, and what is done there must not happen to those of the second.
        let is_same = match parts.headers.get("lagune-account") {
            Some(account) => percent_decode(account.as_bytes()).eq(name.bytes()),
            // A link cannot say it. Then somebody gets their own files.
            None => parts.method.is_safe(),
        };
        if !is_same {
            return Err(why(StatusCode::UNAUTHORIZED, "other_account"));
        }
        connection::know(account, device);
        let who = Who { token, address };
        // To look around, nobody needs files of their own.
        if accounts.demo.is_some() && !parts.method.is_safe() {
            let accounts = accounts.clone();
            let copied = aside(move || {
                let demo = accounts.demo.as_ref();
                demo.map_or(Ok(()), |demo| demo.copy(&who))
            });
            copied.await.map_err(refuse)?;
        }
        Ok(Self(who))
    }
}

/// The token from the cookie, and what the app asks. The token is checked before the body is read.
pub struct Ask<T>(pub Who, pub T);

impl<T: DeserializeOwned + Send> FromRequest<Arc<Accounts>> for Ask<T> {
    type Rejection = Response;

    async fn from_request(request: Request, accounts: &Arc<Accounts>) -> Result<Self, Response> {
        let (mut parts, body) = request.into_parts();
        let Session(who) = Session::from_request_parts(&mut parts, accounts).await?;
        Ok(Self(who, json(Request::from_parts(parts, body)).await?))
    }
}

pub fn why(status: StatusCode, error: &str) -> Response {
    (status, Json(serde_json::json!({ "error": error }))).into_response()
}

/// Unlike to a device, a refusal is a status, because a browser would save anything else as the file.
pub struct Failure(Error);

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
            Error::Refused(Refusal::WrongCode) => why(StatusCode::FORBIDDEN, "code"),
            Error::Refused(Refusal::TwoCodes) => why(StatusCode::FORBIDDEN, "two_codes"),
            // A page from before there were codes takes this status for a sign that it is too old, and says
            // that it has to be loaded again.
            Error::CodeNeeded => why(StatusCode::UNPROCESSABLE_ENTITY, "code_needed"),
            Error::NotUnderstood => StatusCode::BAD_REQUEST.into_response(),
            Error::Changed => why(StatusCode::CONFLICT, "changed"),
            Error::Taken(path) => {
                let why = serde_json::json!({ "error": "taken", "path": path });
                (StatusCode::CONFLICT, Json(why)).into_response()
            }
            Error::Gone(missing) => {
                let why = serde_json::json!({ "error": "gone", "missing": missing });
                (StatusCode::NOT_FOUND, Json(why)).into_response()
            }
            Error::Busy => {
                let later = [(header::RETRY_AFTER, SOON)];
                (later, why(StatusCode::SERVICE_UNAVAILABLE, "busy")).into_response()
            }
            Error::Demo(limit) => match limit {
                Limit::Full => why(StatusCode::INSUFFICIENT_STORAGE, "demo_full"),
                Limit::Over => why(StatusCode::UNAUTHORIZED, "demo_over"),
                Limit::Busy => why(StatusCode::SERVICE_UNAVAILABLE, "demo_busy"),
                Limit::Often => StatusCode::TOO_MANY_REQUESTS.into_response(),
            },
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
                if space::is_full(&error) {
                    why(StatusCode::INSUFFICIENT_STORAGE, "full")
                } else {
                    StatusCode::INTERNAL_SERVER_ERROR.into_response()
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_in_a_list_needs_more_than_the_guess() {
        for letter in ["a", "ä", "\"", "\\", "<", "\0", "\n", "\u{1f}", "\u{7f}"] {
            let name = letter.repeat(255 / letter.len());
            let guess = size_of_entry(&name);
            let entry = Entry {
                id: write_id(FileId(u128::MAX)),
                name: name.clone(),
                folder: false,
                size: Some(i64::MIN),
                changed: Some(i64::MIN),
                files: Some(usize::MAX),
            };
            let mut answer = Answer::new(false);
            serde_json::to_writer(InPage(&mut answer), &entry).unwrap();
            let needed = size_of::<Entry>() + entry.id.len() + name.len() + answer.bytes.len();
            assert!(needed <= guess, "{letter:?}: {needed} bytes, not {guess}");
        }
    }
}
