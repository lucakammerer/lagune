//! The server over HTTP. See the crate `protocol` for what is said.

use std::{io, net::SocketAddr, path::Path, pin::pin, sync::Arc, thread, time::Duration};

use axum::{
    Router,
    body::{Body, Bytes, HttpBody},
    extract::{self, DefaultBodyLimit, FromRequest, State},
    http::{
        Extensions, HeaderMap, StatusCode,
        header::{AUTHORIZATION, CONNECTION, CONTENT_TYPE, ORIGIN, RETRY_AFTER},
    },
    middleware::{Next, from_fn},
    response::{IntoResponse, Response},
    routing::{get as when_get, post},
};
use blake3::Hash;
use futures_util::{StreamExt, stream};
use protocol::{LIMIT, Refusal, SignedIn, Token, decode, encode};
use rustix::process::{Resource, Rlimit, getrlimit, setrlimit};
use serde::{Serialize, de::DeserializeOwned};
use tokio::{
    net::TcpListener, runtime::Runtime, sync::Semaphore, task::spawn_blocking, time::timeout,
};

use crate::{
    Accounts, Error, Limits, Request, Server, Space,
    connection::{self, HEAD},
    demo::{Demo, Who},
    history::age,
    is_missing,
    places::{Place, within},
    shares, sign_ins, web,
};

/// What the server reads from anybody. Unless it is a login, it keeps nothing of that.
pub const SMALL: usize = 64 * 1024;

/// How long that may take. Otherwise strangers could keep connections open for ever, until the system
/// allows no more.
pub const PATIENCE: Duration = Duration::from_secs(30);

/// How long a login can be, in bytes. Strangers can have as many of these in memory as connections.
const LOGIN: usize = 8 * 1024;

/// For what verifies files, which can take hours. There are 512 threads, and the others are for what is
/// quick, such as revoking the device that asked for this.
pub static HALF: Semaphore = Semaphore::const_new(256);

/// For what only looks through the whole journal. Those of one account wait for each other, and each keeps
/// a thread meanwhile. Not a part of [`HALF`], so that this holds up no sync.
pub static LISTS: Semaphore = Semaphore::const_new(64);

/// How many questions about the files of one account are answered at once. Each keeps a thread while it
/// waits for the disk or for the journal of the account, however quick it is itself.
pub const PLACES: usize = 32;

/// Memory for the answers that are more than [`SMALL`], in bytes: for lists for the browsers of one account,
/// as much again for those for its devices, and for all accounts together. A list can be as long as it wants,
/// but one that needs more than this is alone, and nothing is made before there is a place for it.
pub const ANSWERS_OF_ONE: usize = 64 * 1024 * 1024;
pub const ANSWERS: usize = 256 * 1024 * 1024;

/// The same for chunks and for the journal on their way to the devices of one account, so that no list holds
/// up a sync.
pub const TRANSFERS_OF_ONE: usize = 32 * 1024 * 1024;

/// The journal goes to a device in parts of so many bytes. For each device, up to so many are in memory
/// at once: one that is being read, and the others before the system takes them. A device can be asleep.
const PART: usize = 256 * 1024;
const PARTS: usize = 4;

/// What it takes to make a list is never more than so many times its length. So if a guess says more than
/// this for [`SMALL`], the list is not small, and may wait.
const GUESS: usize = 10;

pub type Shared = State<Arc<Accounts>>;
/// Whatever needs longer to look into a small file is not working.
const ENOUGH: Duration = Duration::from_secs(5);

type Answer = Result<Response, Error>;

/// Between two collections of garbage. Each looks at the names of all chunks, and nothing is urgent.
const PAUSE: Duration = Duration::from_secs(6 * 60 * 60);

/// Between two looks for visitors whose hour is over.
const SWEEP: Duration = Duration::from_secs(1);

/// Answers devices for ever, and collects garbage meanwhile. Prints the address when it is ready,
/// because with port 0 the system chooses one. For `days` see
/// [`Server::collect`](crate::Server::collect).
pub fn serve(accounts: Accounts, address: &str, days: Option<u32>) -> Result<(), Error> {
    listen(accounts, address, days, |router| router)
}

/// [`serve`] with a limit on how often one address may try to sign in. Only for a server that nobody but
/// its proxy can reach, because that one says who asks.
pub fn serve_the_internet(
    accounts: Accounts,
    address: &str,
    days: Option<u32>,
) -> Result<(), Error> {
    listen(accounts, address, days, |router| {
        router
            .layer(from_fn(sign_ins::limit))
            .layer(from_fn(shares::limit))
    })
}

/// The website, and the app with made-up files for everybody. There are no accounts and no devices. Calls
/// `ready` when it listens. Nobody but its proxy may reach it, for the same reason as above.
pub fn serve_site(
    folder: &Path,
    address: &str,
    limits: Limits,
    space: Space,
    ready: impl FnOnce(SocketAddr),
) -> Result<(), Error> {
    let demo = Demo::open(folder, limits, Arc::new(space))?;
    let accounts = Arc::new(Accounts::for_visitors(folder, demo)?);
    let same = accounts.clone();
    thread::spawn(move || {
        while let Some(demo) = &same.demo {
            thread::sleep(SWEEP);
            demo.sweep();
        }
    });
    let router = Router::new()
        .route("/health", when_get(health))
        .merge(web::site())
        .merge(web::routes("/demo/", &accounts))
        .with_state(accounts);
    run(router, address, limits.head, Some(limits.patience), ready)
}

fn listen(
    accounts: Accounts,
    address: &str,
    days: Option<u32>,
    protect: impl FnOnce(Router) -> Router,
) -> Result<(), Error> {
    let accounts = Arc::new(accounts);
    let collected = accounts.clone();
    thread::spawn(move || {
        loop {
            thread::sleep(PAUSE);
            collected.collect(days);
        }
    });
    let limited = || DefaultBodyLimit::max(LIMIT);
    let router = Router::new()
        .route("/sync", post(sync))
        .route("/room", post(room).layer(limited()))
        .route("/put", post(put).layer(limited()))
        .route("/get", post(get).layer(limited()))
        .route("/chunks", post(chunks).layer(limited()))
        .route("/versions", post(versions).layer(limited()))
        .route("/deleted", post(deleted).layer(limited()))
        .route("/restore", post(restore).layer(limited()))
        .route("/devices", post(devices).layer(limited()))
        .route("/revoke", post(revoke).layer(limited()))
        .route("/signed-in", post(signed_in).layer(limited()))
        .route(
            "/sign-out",
            post(sign_out).layer(DefaultBodyLimit::max(SMALL)),
        )
        // A batch can be large, and only devices that are logged in get this far.
        .layer(DefaultBodyLimit::disable())
        .route("/login", post(login))
        .layer(from_fn(not_for_pages))
        .route("/health", when_get(health))
        .merge(web::routes("/", &accounts))
        .with_state(accounts);
    run(protect(router), address, HEAD, None, |address| {
        println!("listening on {address}");
    })
}

/// For `head` and `answer` see [`connection::serve`].
fn run(
    router: Router,
    address: &str,
    head: Duration,
    answer: Option<Duration>,
    ready: impl FnOnce(SocketAddr),
) -> Result<(), Error> {
    // Each connection and each file of a journal needs one. Many systems give a process only 1,024 unless
    // it asks for more. If they refuse, that is enough for most.
    let most = getrlimit(Resource::Nofile).maximum;
    let _ = setrlimit(
        Resource::Nofile,
        Rlimit {
            current: most,
            maximum: most,
        },
    );
    let files = getrlimit(Resource::Nofile).current;
    let files = files.and_then(|files| usize::try_from(files).ok());
    let files = files.unwrap_or(usize::MAX);
    Runtime::new()?.block_on(async {
        let listener = TcpListener::bind(address).await?;
        ready(listener.local_addr()?);
        Ok(connection::serve(listener, router, head, answer, files).await?)
    })
}

/// For whoever watches over the server. Anybody can ask, so it says nothing else.
async fn health(State(accounts): Shared) -> Response {
    let check = timeout(ENOUGH, aside(move || accounts.check())).await;
    match check {
        Ok(Ok(())) => "ok".into_response(),
        _ => (StatusCode::SERVICE_UNAVAILABLE, "not ready").into_response(),
    }
}

/// A page of somebody else can send anything to a server on the computer of its visitor, also to one that
/// only listens there. Under a name of its own that leads to this computer, it could even read the
/// answers. So nothing here is for browsers. They always say from which page such a request comes, and
/// our program never does.
async fn not_for_pages(request: extract::Request, next: Next) -> Response {
    if is_from_a_page(request.headers()) {
        StatusCode::FORBIDDEN.into_response()
    } else {
        next.run(request).await
    }
}

pub fn is_from_a_page(headers: &HeaderMap) -> bool {
    headers.contains_key(ORIGIN)
}

/// Hashing a password needs a lot of memory, so that guessing is slow. Many at once would need all of
/// it, and all the threads that devices with a token are waiting for.
static ONE_AT_A_TIME: Semaphore = Semaphore::const_new(1);

/// How many may wait for that. The last of them has to wait for a few seconds.
static IN_LINE: Semaphore = Semaphore::const_new(20);

/// Before a password is hashed, wherever that is. The result has to live until it is done, even if whoever
/// asked hangs up, and not much longer, because everybody who signs in waits for it. [`Error::Busy`] if the
/// line is too long. Whoever is in it keeps their connection.
pub async fn turn_to_hash() -> Result<impl Send + 'static, Error> {
    let stay = connection::stay();
    if let Ok(turn) = ONE_AT_A_TIME.try_acquire() {
        return Ok((turn, stay));
    }
    let _place = IN_LINE.try_acquire().map_err(|_| Error::Busy)?;
    let turn = ONE_AT_A_TIME.acquire().await.map_err(|_| Error::Busy)?;
    Ok((turn, stay))
}

async fn login(State(accounts): Shared, extensions: Extensions, Login(body): Login) -> Answer {
    let turn = turn_to_hash().await?;
    aside(move || {
        let _turn = turn;
        // A program sends a code only after it was told to, and those from before there were any never do.
        let login: (String, String, String, Option<String>) = decode(&body)
            .map(|(name, password, device)| (name, password, device, None))
            .or_else(|_| decode(&body))
            .map_err(|_| Error::NotUnderstood)?;
        let (name, password, device, code) = login;
        let token = accounts.add(&name, &password, code.as_deref(), &device, false);
        sign_ins::note(&accounts, &name, &device, &extensions, &token);
        let token = token?;
        let answer = (accounts.find(&token)?.0, token);
        Ok(encode(&Ok::<_, Refusal>(answer)).into_response())
    })
    .await
}

/// A place among those of the account, and then one of `shared`. In this order, so that nobody keeps a
/// place that others need while they wait for their own account.
///
/// The results have to live until the work is done, even if whoever asked hangs up.
async fn wait_for_place(
    accounts: Arc<Accounts>,
    token: Token,
    shared: Option<&'static Semaphore>,
) -> Result<(impl Send + 'static, impl Send + 'static), Error> {
    let (_, server) = aside(move || accounts.enter(&token)).await?;
    let own = server.places.clone().acquire_owned().await;
    let shared = match shared {
        Some(places) => Some(places.acquire().await),
        None => None,
    };
    Ok((own, shared))
}

/// The answer goes out in parts, which are read from the journal when there is space for them. If one fails,
/// it breaks off, and then it has fewer entries than its beginning says.
async fn sync(State(accounts): Shared, question: Question) -> Answer {
    if !protocol::is_plausible(&question.1) {
        return Err(Error::NotUnderstood);
    }
    let Question(token, body) = question;
    let same = accounts.clone();
    let work = move |device, server: &Server| {
        let (number, cursor, batch) = decode(&body).map_err(|_| Error::NotUnderstood)?;
        // Nobody needs this, so it must not keep a device from its files.
        if let Err(error) = same.hear(device, Some(cursor)) {
            eprintln!("{error:?}");
        }
        server.accept(&Request {
            device,
            number,
            cursor,
            batch,
        })?;
        let entries = server.entries_after(cursor)?;
        let (part, _) = server.part(entries.clone(), PART)?;
        Ok((entries, part, server.transfers.clone()))
    };
    let result = with_files(accounts.clone(), token, Some(&HALF), work).await?;
    let (entries, part, transfers) = result;
    // A list begins with its length.
    let len = (entries.end - entries.start).unsigned_abs();
    let len = encode(&Ok::<_, Refusal>(len));
    if part.len() <= SMALL {
        return Ok([len, part].concat().into_response());
    }
    // Nobody keeps one while they wait.
    drop(part);
    let from = [transfers, accounts.answers.clone()];
    let place = Place::memory(from, PARTS * PART, PATIENCE).await;
    let place = Arc::new(place.ok_or(Error::Busy)?);
    // This also notices if somebody has revoked the device since the last one.
    let read = move |entries| {
        let read = move |_, server: &Server| server.part(entries, PART);
        with_files(accounts.clone(), token, None, read)
    };
    let (part, left) = read(entries).await?;
    let first = [Bytes::from(len), within(&place, part)];
    let rest = stream::try_unfold(left, move |left| {
        let part = (!left.is_empty()).then(|| read(left));
        let place = place.clone();
        async move {
            let Some(part) = part else {
                return Ok(None);
            };
            match part.await {
                Ok((part, left)) => Ok(Some((within(&place, part), left))),
                Err(error) => {
                    // The device only sees that the answer breaks off.
                    if !matches!(error, Error::Refused(_)) {
                        eprintln!("{error:?}");
                    }
                    Err(io::Error::other(format!("{error:?}")))
                }
            }
        }
    });
    let parts = stream::iter(first.map(Ok)).chain(rest);
    let kind = [(CONTENT_TYPE, "application/octet-stream")];
    Ok((kind, Body::from_stream(parts)).into_response())
}

/// Before a device sends many chunks, it says how many bytes they are together. Then none of them travels
/// for nothing.
async fn room(State(accounts): Shared, question: Question) -> Answer {
    let work = |device, server: &Server, len| server.make_room(device, len);
    answer_device(accounts, question, None, Some(0), work).await
}

async fn put(State(accounts): Shared, question: Question) -> Answer {
    let work = |device, server: &Server, bytes: Vec<u8>| server.put_one(device, &bytes);
    answer_device(accounts, question, None, Some(0), work).await
}

async fn get(State(accounts): Shared, question: Question) -> Answer {
    let work = |_, server: &Server, hash| {
        server.store.get(&hash).map_err(|error| {
            if is_missing(&error) {
                Refusal::Missing(vec![hash]).into()
            } else {
                Error::from(error)
            }
        })
    };
    answer_device(accounts, question, None, Some(0), work).await
}

async fn chunks(State(accounts): Shared, question: Question) -> Answer {
    let work = |_, server: &Server, content| server.chunks(content);
    answer_device(accounts, question, None, Some(0), work).await
}

async fn versions(State(accounts): Shared, question: Question) -> Answer {
    let work = |_, server: &Server, path: String| server.versions(&path);
    answer_device(accounts, question, Some(&LISTS), None, work).await
}

async fn deleted(State(accounts): Shared, question: Question) -> Answer {
    let work = |_, server: &Server, ()| server.deleted();
    answer_device(accounts, question, Some(&LISTS), None, work).await
}

async fn restore(State(accounts): Shared, question: Question) -> Answer {
    let work = |device, server: &Server, (path, version): (String, i64)| {
        server.restore(device, &path, version)
    };
    // It verifies a file too.
    answer_device(accounts, question, Some(&HALF), Some(0), work).await
}

async fn devices(State(accounts): Shared, Question(token, body): Question) -> Answer {
    answer(body, move |()| accounts.devices(&token)).await
}

async fn revoke(State(accounts): Shared, Question(token, body): Question) -> Answer {
    answer(body, move |device| accounts.revoke(&token, device)).await
}

async fn signed_in(State(accounts): Shared, Question(token, body): Question) -> Answer {
    answer(body, move |()| {
        let known = accounts.known(&token, None)?.into_iter();
        let known = known.map(|it| SignedIn {
            device: it.device,
            name: it.name,
            age: it.time.map(age),
        });
        Ok(known.collect::<Vec<_>>())
    })
    .await
}

/// Another device or browser of the account, or all others.
async fn sign_out(State(accounts): Shared, Question(token, body): Question) -> Answer {
    let turn = turn_to_hash().await?;
    answer(body, move |(password, device): (String, Option<i64>)| {
        let is_right = accounts.sign_out(&token, &password, None, device, turn)?;
        match is_right {
            true => Ok(()),
            false => Err(Refusal::Denied.into()),
        }
    })
    .await
}

fn for_lists(server: &Server) -> (Arc<Semaphore>, usize) {
    (server.answers.clone(), ANSWERS_OF_ONE)
}

fn for_transfers(server: &Server) -> (Arc<Semaphore>, usize) {
    (server.transfers.clone(), TRANSFERS_OF_ONE)
}

/// What a device asks about the files of its account. Without a `size` it is a list, and otherwise what a
/// download or an upload needs. For the rest see [`tell`].
async fn answer_device<Q, A>(
    accounts: Arc<Accounts>,
    Question(token, body): Question,
    places: Option<&'static Semaphore>,
    size: Option<usize>,
    work: impl Fn(i64, &Server, Q) -> Result<A, Error> + Send + Sync + 'static,
) -> Answer
where
    Q: DeserializeOwned,
    A: Serialize,
{
    let who = Who {
        token,
        address: None,
    };
    let of = match size {
        None => for_lists,
        Some(_) => for_transfers,
    };
    let answer = tell(accounts, who, places, of, size, move |device, server| {
        let question = decode(&body).map_err(|_| Error::NotUnderstood)?;
        Ok(encode(&Ok::<_, Refusal>(work(device, server, question)?)))
    });
    Ok(answer.await?.into_response())
}

/// [`with_files`] for `work` that makes an answer. That has a place in memory until it is sent. `of` says
/// from what, and what one answer counts for at most. `size` is how much it takes to make it, in bytes, and
/// never too little, or `None` if nobody knows before.
///
/// If there is no place for an answer of more than [`SMALL`], `work` runs a second time. So it may only read,
/// unless its answer is always small.
pub async fn tell(
    accounts: Arc<Accounts>,
    who: Who,
    places: Option<&'static Semaphore>,
    of: fn(&Server) -> (Arc<Semaphore>, usize),
    size: Option<usize>,
    work: impl Fn(i64, &Server) -> Result<Vec<u8>, Error> + Send + Sync + 'static,
) -> Result<Bytes, Error> {
    let token = who.token;
    if let Some(demo) = &accounts.demo {
        // Not after the work: many at once would have all of their answers in memory while they wait.
        let place = demo.place_for_answer(&who).await;
        let mut place = place.ok_or(Error::Busy)?;
        let answer = with_files(accounts, token, places, work).await?;
        place.shrink(answer.len());
        return Ok(within(&Arc::new(place), answer));
    }
    let same = accounts.clone();
    let (_, server) = aside(move || same.enter(&token)).await?;
    let memory = |bytes: usize, patience| {
        let (own, most) = of(&server);
        Place::memory([own, accounts.answers.clone()], bytes.min(most), patience)
    };
    let mut place = None;
    if let Some(size) = size.filter(|size| *size > GUESS * SMALL) {
        place = Some(memory(size, PATIENCE).await.ok_or(Error::Busy)?);
    }
    let work = Arc::new(work);
    loop {
        let turn = match size {
            Some(_) => None,
            None => server.turn.clone().acquire_owned().await.ok(),
        };
        let (work, taken) = (work.clone(), place.take());
        // Both have to live until the work is done, even if whoever asked hangs up.
        let make = move |device, server: &Server| Ok((work(device, server)?, taken, turn));
        let (answer, taken, turn) = with_files(accounts.clone(), token, places, make).await?;
        let len = answer.len();
        if len <= SMALL {
            return Ok(answer.into());
        }
        let taken = match taken {
            Some(taken) => Some(taken),
            None => memory(len, Duration::ZERO).await,
        };
        if let Some(mut taken) = taken {
            taken.shrink(len);
            return Ok(within(&Arc::new(taken), answer));
        }
        // It is made again when there is a place, or everybody who waits would have one.
        drop((answer, turn));
        place = Some(memory(len, PATIENCE).await.ok_or(Error::Busy)?);
    }
}

/// Works with the files of an account, with one of `places` if they are not `None`. `work` gets the
/// number of the device too.
pub async fn with_files<T: Send + 'static>(
    accounts: Arc<Accounts>,
    token: Token,
    places: Option<&'static Semaphore>,
    work: impl FnOnce(i64, &Server) -> Result<T, Error> + Send + 'static,
) -> Result<T, Error> {
    let turn = wait_for_place(accounts.clone(), token, places).await?;
    aside(move || {
        // Others wait for this one.
        let _turn = turn;
        let (device, server) = accounts.enter(&token)?;
        let result = work(device, &server);
        // It may have been revoked meanwhile, because a disk can hang and verifying files can take
        // hours. Then nothing of this is its business any more.
        accounts.find(&token)?;
        result
    })
    .await
}

async fn answer<Q, A>(
    body: Bytes,
    work: impl FnOnce(Q) -> Result<A, Error> + Send + 'static,
) -> Answer
where
    Q: DeserializeOwned,
    A: Serialize,
{
    aside(move || match decode(&body) {
        Ok(question) => Ok(encode(&Ok::<_, Refusal>(work(question)?)).into_response()),
        Err(_) => Ok(StatusCode::BAD_REQUEST.into_response()),
    })
    .await
}

/// Works on a thread that may wait for the disk, so that others get answers meanwhile.
pub async fn aside<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, Error> + Send + 'static,
) -> Result<T, Error> {
    spawn_blocking(work).await.map_err(io::Error::from)?
}

/// When to try again after [`Error::Busy`], in seconds.
pub const SOON: &str = "5";

impl IntoResponse for Error {
    fn into_response(self) -> Response {
        match self {
            Self::Refused(refusal) => encode(&Err::<(), _>(refusal)).into_response(),
            Self::NotUnderstood => StatusCode::BAD_REQUEST.into_response(),
            // A program from before there were codes shows no more of any answer than this number. A
            // refusal would look like a wrong password there.
            Self::CodeNeeded => StatusCode::UPGRADE_REQUIRED.into_response(),
            Self::Busy => {
                let later = [(RETRY_AFTER, SOON)];
                (StatusCode::SERVICE_UNAVAILABLE, later).into_response()
            }
            error => {
                eprintln!("{error:?}");
                StatusCode::INTERNAL_SERVER_ERROR.into_response()
            }
        }
    }
}

/// The token of a device that is logged in, and what it asks. The token is checked before the body is
/// read.
struct Question(Token, Bytes);

impl FromRequest<Arc<Accounts>> for Question {
    type Rejection = Response;

    async fn from_request(
        request: extract::Request,
        accounts: &Arc<Accounts>,
    ) -> Result<Self, Response> {
        let token = request
            .headers()
            .get(AUTHORIZATION)
            .and_then(|value| value.as_bytes().strip_prefix(b"Bearer "))
            .and_then(|token| Hash::from_hex(token).ok());
        let check = |token: Hash| {
            let accounts = accounts.clone();
            aside(move || Ok((token, accounts.check_device(token.as_bytes())?)))
        };
        // So that the device asks the next one on another connection.
        let hang_up = |error: Error| ([(CONNECTION, "close")], error).into_response();
        let known = match token {
            Some(token) => check(token).await,
            None => Err(Refusal::Denied.into()),
        };
        let small = request
            .body()
            .size_hint()
            .upper()
            .is_some_and(|len| len <= SMALL as u64);
        match known {
            Ok((token, (device, account))) => {
                connection::know(account, device);
                let mut body = pin!(Bytes::from_request(request, accounts));
                loop {
                    if let Ok(body) = timeout(PATIENCE, &mut body).await {
                        let body = body.map_err(IntoResponse::into_response)?;
                        return Ok(Self(token.into(), body));
                    }
                    // The line may be slow, but whoever was revoked meanwhile is a stranger.
                    check(token).await.map_err(hang_up)?;
                }
            }
            Err(error) => {
                // Otherwise the server would hang up while the end is on the way, and the next
                // question on this connection would fail.
                if small && read_the_rest(request.into_body()).await {
                    return Err(error.into_response());
                }
                Err(hang_up(error))
            }
        }
    }
}

/// Reads it and keeps nothing of it. False if it did not end in time.
pub async fn read_the_rest(body: Body) -> bool {
    let mut rest = body.into_data_stream();
    let read = async {
        while let Some(part) = rest.next().await {
            if part.is_err() {
                return false;
            }
        }
        true
    };
    timeout(PATIENCE, read).await.unwrap_or(false)
}

/// What anybody may ask.
struct Login(Bytes);

impl FromRequest<Arc<Accounts>> for Login {
    type Rejection = Response;

    async fn from_request(
        request: extract::Request,
        _accounts: &Arc<Accounts>,
    ) -> Result<Self, Response> {
        read_login(request.into_body()).await.map(Self)
    }
}

/// The body of a login. It is copied, so that it needs no more memory than it is long, in however many parts
/// it arrives.
pub async fn read_login(body: Body) -> Result<Bytes, Response> {
    let mut body = body.into_data_stream();
    let read = async {
        let mut login: Vec<u8> = Vec::new();
        while let Some(part) = body.next().await {
            let part = part.map_err(|_| StatusCode::BAD_REQUEST)?;
            if part.len() > LOGIN - login.len() {
                return Err(StatusCode::PAYLOAD_TOO_LARGE);
            }
            login.extend_from_slice(&part);
        }
        Ok(login)
    };
    let read = timeout(PATIENCE, read).await;
    let login = read.unwrap_or(Err(StatusCode::REQUEST_TIMEOUT));
    login.map(Bytes::from).map_err(IntoResponse::into_response)
}
