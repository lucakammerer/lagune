//! The connections of the server, which do not last for whoever only keeps them open.

use std::{
    collections::HashMap,
    io::{self, ErrorKind, IoSlice},
    pin::{Pin, pin},
    sync::{Arc, Mutex},
    task::{Context, Poll, ready},
    time::Duration,
};

use axum::{Router, http::Extensions};
use futures_util::future::select;
use hyper::{Request, body::Incoming, server::conn::http1, service::Service, service::service_fn};
use hyper_util::{
    rt::{TokioIo, TokioTimer},
    service::TowerToHyperService,
};
use tokio::{
    io::{AsyncRead, AsyncWrite, ReadBuf},
    net::{TcpListener, TcpStream},
    sync::oneshot,
    time::{Sleep, sleep},
};

use crate::lock;

/// How long the head of a request may take, also the first byte of the next one. Longer than proxies keep a
/// connection that nobody needs (Traefik 90 seconds), or they would send something on one that ends.
pub const HEAD: Duration = Duration::from_secs(120);

/// How much of it `hyper` reads before it refuses, in bytes. What comes together with the end of that counts
/// too, so a head of twice this can pass. By itself it would take 400 KB from anybody.
const LONGEST_HEAD: usize = 32 * 1024;

/// How many there are at once, if the process may have twice as many open files. The other half is for the
/// chunks and the journals. Each needs about 50 KB while a stranger only keeps it open.
const MOST: usize = 1_000;

/// What the system keeps of an answer for one connection of the demo, in bytes. By itself it takes up to 4 MB
/// for a reader that is slow, and a container has to count that as its own memory.
const UNSENT: usize = 256 * 1024;

/// Answers for ever. `answer` is how long a whole answer may take from its first byte on, if there is a
/// limit. `files` is how many the process may have open.
pub async fn serve(
    listener: TcpListener,
    router: Router,
    head: Duration,
    answer: Option<Duration>,
    files: usize,
) -> io::Result<()> {
    let guests = Arc::new(Guests::new(MOST.min(files / 2)));
    let mut http = http1::Builder::new();
    http.timer(TokioTimer::new())
        .header_read_timeout(head)
        .max_buf_size(LONGEST_HEAD);
    loop {
        let stream = match listener.accept().await {
            Ok((stream, _)) => stream,
            Err(error) => {
                // Whoever wanted to connect is gone, or the process has too many open files. That gets
                // better only when others end.
                let is_gone = matches!(
                    error.kind(),
                    ErrorKind::ConnectionRefused
                        | ErrorKind::ConnectionAborted
                        | ErrorKind::ConnectionReset
                );
                if !is_gone {
                    eprintln!("{error}");
                    sleep(Duration::from_secs(1)).await;
                }
                continue;
            }
        };
        if answer.is_some() {
            // If the system refuses, it only needs more memory.
            let _ = rustix::net::sockopt::set_socket_send_buffer_size(&stream, UNSENT);
        }
        let stream = Paced {
            stream,
            patience: answer,
            end: None,
        };
        let (guest, sent_away) = guests.enter();
        let router = TowerToHyperService::new(router.clone());
        let service = service_fn(move |mut request: Request<Incoming>| {
            guest.asks(false);
            request.extensions_mut().insert(guest.clone());
            router.call(request)
        });
        let connection = http.serve_connection(TokioIo::new(stream), service);
        tokio::spawn(async move {
            let connection = pin!(connection);
            // If it breaks off, nobody is there who could be told.
            drop(select(connection, sent_away).await);
        });
    }
}

/// Everybody who has a connection. If there are too many, one of them has to go for the next one, so nobody
/// can keep others out by staying.
struct Guests {
    most: usize,
    open: Mutex<Open>,
}

#[derive(Default)]
struct Open {
    /// By the number of the guest.
    guests: HashMap<u64, Entry>,
    /// Counts connections and requests, as a clock on which no two of them are at the same time.
    now: u64,
}

struct Entry {
    /// The lowest one goes first: whether the last request came with a valid key, and when that was. What
    /// counts is only the last one, because a proxy uses a connection for one visitor after the other.
    rank: (bool, u64),
    /// When this is gone, the connection ends.
    _end: oneshot::Sender<()>,
}

/// One connection, in the extensions of each of its requests.
struct Guest {
    number: u64,
    all: Arc<Guests>,
}

impl Guests {
    fn new(most: usize) -> Self {
        Self {
            most,
            open: Mutex::default(),
        }
    }

    /// Also returns what is done when this one has to go.
    fn enter(self: &Arc<Self>) -> (Arc<Guest>, oneshot::Receiver<()>) {
        let (end, sent_away) = oneshot::channel();
        let mut open = lock(&self.open);
        if open.guests.len() >= self.most {
            let first = open.guests.iter().min_by_key(|(_, it)| it.rank);
            if let Some(first) = first.map(|(number, _)| *number) {
                open.guests.remove(&first);
            }
        }
        let number = open.tick();
        let entry = Entry {
            rank: (false, number),
            _end: end,
        };
        open.guests.insert(number, entry);
        let all = self.clone();
        (Arc::new(Guest { number, all }), sent_away)
    }
}

impl Open {
    fn tick(&mut self) -> u64 {
        self.now += 1;
        self.now
    }
}

impl Guest {
    /// For something, now, and with a valid key if `is_known`.
    fn asks(&self, is_known: bool) {
        let mut open = lock(&self.all.open);
        let now = open.tick();
        if let Some(entry) = open.guests.get_mut(&self.number) {
            entry.rank = (is_known, now);
        }
    }
}

impl Drop for Guest {
    fn drop(&mut self) {
        lock(&self.all.open).guests.remove(&self.number);
    }
}

/// The request with these came with a valid key, so its connection stays as long as there are others that
/// can go.
pub fn know(extensions: &Extensions) {
    if let Some(guest) = extensions.get::<Arc<Guest>>() {
        guest.asks(true);
    }
}

/// Fails to write when an answer has taken too long, whether the other side reads nothing or a little now
/// and then. Then everything goes that was kept for it.
struct Paced {
    stream: TcpStream,
    patience: Option<Duration>,
    /// Of the answer that is being sent.
    end: Option<Pin<Box<Sleep>>>,
}

impl Paced {
    /// `written` is what came of a try to write.
    fn unless_too_late<T>(
        &mut self,
        context: &mut Context<'_>,
        written: Poll<io::Result<T>>,
    ) -> Poll<io::Result<T>> {
        let Some(patience) = self.patience else {
            return written;
        };
        let end = self.end.get_or_insert_with(|| Box::pin(sleep(patience)));
        match end.as_mut().poll(context) {
            Poll::Ready(()) => Poll::Ready(Err(ErrorKind::TimedOut.into())),
            Poll::Pending => written,
        }
    }
}

impl AsyncRead for Paced {
    fn poll_read(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let before = buffer.filled().len();
        ready!(Pin::new(&mut self.stream).poll_read(context, buffer))?;
        // The next request, or more of this one. While an answer is sent, at most one piece is read.
        if buffer.filled().len() > before {
            self.end = None;
        }
        Poll::Ready(Ok(()))
    }
}

impl AsyncWrite for Paced {
    fn poll_write(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<io::Result<usize>> {
        let written = Pin::new(&mut self.stream).poll_write(context, bytes);
        self.unless_too_late(context, written)
    }

    fn poll_write_vectored(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
        bytes: &[IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        let written = Pin::new(&mut self.stream).poll_write_vectored(context, bytes);
        self.unless_too_late(context, written)
    }

    fn is_write_vectored(&self) -> bool {
        self.stream.is_write_vectored()
    }

    fn poll_flush(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_flush(context)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_shutdown(context)
    }
}

#[cfg(test)]
mod tests {
    use tokio::sync::oneshot::error::TryRecvError;

    use super::*;

    fn is_gone((_, sent_away): &mut (Arc<Guest>, oneshot::Receiver<()>)) -> bool {
        sent_away.try_recv() == Err(TryRecvError::Closed)
    }

    #[test]
    fn whoever_asks_with_a_key_stays() {
        let guests = Arc::new(Guests::new(3));
        let mut open: Vec<_> = (0..3).map(|_| guests.enter()).collect();
        open[0].0.asks(true);
        // The others are strangers, and the last one asked for something before the second one did.
        open[1].0.asks(false);
        // In the order in which they have to go.
        for next in [2, 1] {
            open.push(guests.enter());
            open.last().unwrap().0.asks(true);
            for (number, guest) in open.iter_mut().enumerate() {
                assert_eq!(is_gone(guest), number == 2 || number == next, "{number}");
            }
        }
        // A proxy may use it for a stranger next.
        open[4].0.asks(false);
        open.push(guests.enter());
        assert!(is_gone(&mut open[4]));
        // Nobody can keep others out with a key either.
        open[5].0.asks(true);
        open.push(guests.enter());
        assert!(is_gone(&mut open[0]));
        drop(open);
        assert!(lock(&guests.open).guests.is_empty());
    }
}
