//! The server over HTTP. See the crate `protocol` for what is said.

use std::{io, sync::Arc, thread, time::Duration};

use axum::{
    Router,
    body::Bytes,
    extract::{DefaultBodyLimit, FromRequestParts, State},
    http::{
        StatusCode,
        header::{AUTHORIZATION, CONNECTION},
        request::Parts,
    },
    response::{IntoResponse, Response},
    routing::post,
};
use blake3::Hash;
use protocol::{Refusal, Token, decode, encode};
use serde::{Serialize, de::DeserializeOwned};
use tokio::{net::TcpListener, runtime::Runtime, sync::Semaphore, task::spawn_blocking};

use crate::{Accounts, Error, Request, is_missing};

type Shared = State<Arc<Accounts>>;
type Answer = Result<Response, Error>;

/// Between two collections of garbage. Each looks at the names of all chunks, and nothing is urgent.
const PAUSE: Duration = Duration::from_secs(6 * 60 * 60);

/// Answers devices for ever, and collects garbage meanwhile. Prints the address when it is ready,
/// because with port 0 the system chooses one. For `days` see
/// [`Server::collect`](crate::Server::collect).
pub fn serve(accounts: Accounts, address: &str, days: Option<u32>) -> Result<(), Error> {
    let accounts = Arc::new(accounts);
    let collected = accounts.clone();
    thread::spawn(move || {
        loop {
            thread::sleep(PAUSE);
            collected.collect(days);
        }
    });
    let router = Router::new()
        .route("/sync", post(sync))
        .route("/put", post(put))
        .route("/get", post(get))
        .route("/chunks", post(chunks))
        .route("/versions", post(versions))
        .route("/deleted", post(deleted))
        .route("/restore", post(restore))
        .route("/devices", post(devices))
        .route("/revoke", post(revoke))
        // A batch can be large, and only devices that are logged in get this far.
        .layer(DefaultBodyLimit::disable())
        .route("/login", post(login))
        .with_state(accounts);
    Runtime::new()?.block_on(async {
        let listener = TcpListener::bind(address).await?;
        println!("listening on {}", listener.local_addr()?);
        Ok(axum::serve(listener, router).await?)
    })
}

async fn login(State(accounts): Shared, body: Bytes) -> Answer {
    // Hashing a password needs a lot of memory, so that guessing is slow. Many at once would need
    // all of it, and all the threads that devices with a token are waiting for.
    static ONE_AT_A_TIME: Semaphore = Semaphore::const_new(1);
    let permit = ONE_AT_A_TIME.acquire().await;
    answer(
        body,
        move |(name, password, device): (String, String, String)| {
            // Not released before this is done, even if whoever asked hangs up.
            let _permit = permit;
            let token = accounts.login(&name, &password, &device)?;
            Ok((accounts.find(&token)?.0, token))
        },
    )
    .await
}

async fn sync(State(accounts): Shared, LoggedIn(token): LoggedIn, body: Bytes) -> Answer {
    answer(body, move |(number, cursor, batch)| {
        let (device, server) = accounts.enter(&token)?;
        server.handle(&Request {
            device,
            number,
            cursor,
            batch,
        })
    })
    .await
}

async fn put(State(accounts): Shared, LoggedIn(token): LoggedIn, body: Bytes) -> Answer {
    answer(body, move |bytes: Vec<u8>| {
        let (_, server) = accounts.enter(&token)?;
        Ok(server.store.put(&bytes)?)
    })
    .await
}

async fn get(State(accounts): Shared, LoggedIn(token): LoggedIn, body: Bytes) -> Answer {
    answer(body, move |hash| {
        let (_, server) = accounts.enter(&token)?;
        server.store.get(&hash).map_err(|error| {
            if is_missing(&error) {
                Refusal::Missing(vec![hash]).into()
            } else {
                Error::from(error)
            }
        })
    })
    .await
}

async fn chunks(State(accounts): Shared, LoggedIn(token): LoggedIn, body: Bytes) -> Answer {
    answer(body, move |content| {
        let (_, server) = accounts.enter(&token)?;
        server.chunks(content)
    })
    .await
}

async fn versions(State(accounts): Shared, LoggedIn(token): LoggedIn, body: Bytes) -> Answer {
    answer(body, move |path: String| {
        let (_, server) = accounts.enter(&token)?;
        server.versions(&path)
    })
    .await
}

async fn deleted(State(accounts): Shared, LoggedIn(token): LoggedIn, body: Bytes) -> Answer {
    answer(body, move |()| accounts.enter(&token)?.1.deleted()).await
}

async fn restore(State(accounts): Shared, LoggedIn(token): LoggedIn, body: Bytes) -> Answer {
    answer(body, move |(path, version): (String, i64)| {
        let (device, server) = accounts.enter(&token)?;
        server.restore(device, &path, version)
    })
    .await
}

async fn devices(State(accounts): Shared, LoggedIn(token): LoggedIn, body: Bytes) -> Answer {
    answer(body, move |()| accounts.devices(&token)).await
}

async fn revoke(State(accounts): Shared, LoggedIn(token): LoggedIn, body: Bytes) -> Answer {
    answer(body, move |device| accounts.revoke(&token, device)).await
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
async fn aside<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, Error> + Send + 'static,
) -> Result<T, Error> {
    spawn_blocking(work).await.map_err(io::Error::from)?
}

impl IntoResponse for Error {
    fn into_response(self) -> Response {
        match self {
            Self::Refused(refusal) => encode(&Err::<(), _>(refusal)).into_response(),
            error => {
                eprintln!("{error:?}");
                StatusCode::INTERNAL_SERVER_ERROR.into_response()
            }
        }
    }
}

/// The token of a device that is logged in. It is checked before the body is read.
struct LoggedIn(Token);

impl FromRequestParts<Arc<Accounts>> for LoggedIn {
    type Rejection = Response;

    async fn from_request_parts(
        parts: &mut Parts,
        accounts: &Arc<Accounts>,
    ) -> Result<Self, Response> {
        let token = parts
            .headers
            .get(AUTHORIZATION)
            .and_then(|value| value.as_bytes().strip_prefix(b"Bearer "))
            .and_then(|token| Hash::from_hex(token).ok());
        let accounts = accounts.clone();
        let device = aside(move || {
            let token = token.ok_or(Refusal::Denied)?;
            accounts.find(token.as_bytes())?;
            Ok(Self(token.into()))
        });
        // Without the body, the connection is of no use after this. A device that does not know that
        // may lose its next request.
        let refuse = |error: Error| ([(CONNECTION, "close")], error).into_response();
        device.await.map_err(refuse)
    }
}
