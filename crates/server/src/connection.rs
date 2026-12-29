//! The connections of the server, which do not last for whoever only keeps them open.

use std::{
    cmp::Reverse,
    collections::HashMap,
    io::{self, ErrorKind, IoSlice},
    pin::{Pin, pin},
    sync::{Arc, Mutex},
    task::{Context, Poll, ready},
    time::Duration,
};

use axum::Router;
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
/// chunks and the journals. Each needs up to 80 KB while a stranger only keeps it open.
const MOST: usize = 600;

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
        let service = service_fn(move |request: Request<Incoming>| {
            // Until somebody looks at its key.
            asks(None);
            router.call(request)
        });
        let connection = http.serve_connection(TokioIo::new(stream), service);
        let answers = async move {
            let connection = pin!(connection);
            // If it breaks off, nobody is there who could be told.
            drop(select(connection, sent_away).await);
        };
        tokio::spawn(GUEST.scope(guest, answers));
    }
}

tokio::task_local! {
    /// Whose requests this task answers.
    static GUEST: Guest;
}

/// The request that is being answered came with a valid key of this device. In the demo, where everybody can
/// have as many keys as they like, `account` is an address.
pub fn know(account: String, device: i64) {
    asks(Some((account, device)));
}

/// Ends every connection of this account that has a [`Stay`], because whoever reads nothing would keep that.
/// Not the others: a proxy could be about to send something of somebody else on one of them.
pub fn end(account: &str) {
    let is_other = |entry: &Entry| entry.holder.as_ref().is_none_or(|it| it.0 != account);
    let _ = GUEST.try_with(|guest| {
        let mut open = lock(&guest.all.open);
        open.guests.retain(|_, it| !it.stays || is_other(it));
    });
}

fn asks(holder: Option<Holder>) {
    let _ = GUEST.try_with(|guest| guest.asks(holder));
}

/// Its connection does not have to go for others as long as the result lives. Only for what few can have at
/// once.
pub fn stay() -> Option<Stay> {
    GUEST.try_with(Guest::stay).ok()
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

/// An account and one of its devices.
type Holder = (String, i64);

struct Entry {
    /// When the last request came, or the connection if there was none yet.
    last: u64,
    /// Whose key came with it, if that was valid. What counts is only the last request, because a proxy uses
    /// a connection for one visitor after the other.
    holder: Option<Holder>,
    /// See [`stay`].
    stays: bool,
    /// When this is gone, the connection ends.
    _end: oneshot::Sender<()>,
}

/// One connection.
struct Guest {
    number: u64,
    all: Arc<Guests>,
}

/// See [`stay`].
pub struct Stay {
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
    fn enter(self: &Arc<Self>) -> (Guest, oneshot::Receiver<()>) {
        let (end, sent_away) = oneshot::channel();
        let mut open = lock(&self.open);
        if open.guests.len() >= self.most
            && let Some(first) = open.first_to_go(self.most)
        {
            open.guests.remove(&first);
        }
        let number = open.tick();
        let entry = Entry {
            last: number,
            holder: None,
            stays: false,
            _end: end,
        };
        open.guests.insert(number, entry);
        let all = self.clone();
        (Guest { number, all }, sent_away)
    }
}

impl Open {
    fn tick(&mut self) -> u64 {
        self.now += 1;
        self.now
    }

    /// The oldest stranger, unless those with a key have more than half of the places. Then it is one of the
    /// device that has the most, of the account that has the most. So whoever comes with many only takes
    /// them from themselves, and there is always room for those whose key nobody has looked at yet.
    fn first_to_go(&self, most: usize) -> Option<u64> {
        let mut accounts = HashMap::<&String, usize>::new();
        let mut devices = HashMap::<&Holder, usize>::new();
        for holder in self.guests.values().filter_map(|it| it.holder.as_ref()) {
            *accounts.entry(&holder.0).or_default() += 1;
            *devices.entry(holder).or_default() += 1;
        }
        let are_too_many = accounts.values().sum::<usize>() > most / 2;
        let can_go = self.guests.iter().filter(|(_, it)| !it.stays);
        let first = can_go.min_by_key(|(_, it)| {
            let holder = it.holder.as_ref();
            let share = holder.map(|holder| (accounts[&holder.0], devices[holder]));
            (share.is_some() != are_too_many, Reverse(share), it.last)
        });
        first.map(|(number, _)| *number)
    }
}

impl Guest {
    /// For something, now, and with a valid key if there is a `holder`.
    fn asks(&self, holder: Option<Holder>) {
        let mut open = lock(&self.all.open);
        let now = open.tick();
        if let Some(entry) = open.guests.get_mut(&self.number) {
            entry.last = now;
            entry.holder = holder;
        }
    }

    fn stay(&self) -> Stay {
        if let Some(entry) = lock(&self.all.open).guests.get_mut(&self.number) {
            entry.stays = true;
        }
        Stay {
            number: self.number,
            all: self.all.clone(),
        }
    }
}

impl Drop for Guest {
    fn drop(&mut self) {
        lock(&self.all.open).guests.remove(&self.number);
    }
}

impl Drop for Stay {
    fn drop(&mut self) {
        let mut open = lock(&self.all.open);
        let now = open.tick();
        if let Some(entry) = open.guests.get_mut(&self.number) {
            // Many can have come meanwhile, and the answer is still to be sent.
            entry.last = now;
            entry.stays = false;
        }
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

    /// Which of these had to go. They are in the order in which they came.
    fn gone(guests: &mut [(Guest, oneshot::Receiver<()>)]) -> Vec<usize> {
        let mut gone = Vec::new();
        for (number, (_, sent_away)) in guests.iter_mut().enumerate() {
            if sent_away.try_recv() == Err(TryRecvError::Closed) {
                gone.push(number);
            }
        }
        gone
    }

    fn key(account: &str, device: i64) -> Option<Holder> {
        Some((account.into(), device))
    }

    #[test]
    fn whoever_asks_with_a_key_stays() {
        let guests = Arc::new(Guests::new(4));
        let mut open: Vec<_> = (0..4).map(|_| guests.enter()).collect();
        open[0].0.asks(key("ada", 1));
        // The others are strangers, and this one asked for something after they came.
        open[1].0.asks(None);
        open.push(guests.enter());
        assert_eq!(gone(&mut open), [2]);
        open[4].0.asks(key("bob", 2));
        open.push(guests.enter());
        assert_eq!(gone(&mut open), [2, 3]);
        // A proxy may use it for a stranger next.
        open[4].0.asks(None);
        open.extend((0..3).map(|_| guests.enter()));
        assert_eq!(gone(&mut open), [1, 2, 3, 4, 5]);
        drop(open);
        assert!(lock(&guests.open).guests.is_empty());
    }

    #[test]
    fn whoever_has_many_takes_places_only_from_themselves() {
        let guests = Arc::new(Guests::new(10));
        let enter = |holder| {
            let guest = guests.enter();
            guest.0.asks(holder);
            guest
        };
        let mut open = vec![enter(key("ada", 1)), enter(key("bob", 2))];
        // Another device of the same account.
        open.extend((0..100).map(|_| enter(key("ada", 3))));
        // Nobody has looked at the key of this one yet.
        open.push(enter(None));
        // An account that makes itself a new device each time.
        open.extend((0..100).map(|device| enter(key("eve", device))));
        let gone = gone(&mut open);
        assert_eq!(gone.len(), open.len() - 10);
        for other in [0, 1, 102] {
            assert!(!gone.contains(&other), "{other}");
        }
    }

    #[test]
    fn whoever_waits_for_a_password_stays() {
        let guests = Arc::new(Guests::new(4));
        let mut open: Vec<_> = (0..4).map(|_| guests.enter()).collect();
        let stay = open[0].0.stay();
        open.extend((0..10).map(|_| guests.enter()));
        assert!(!gone(&mut open).contains(&0));
        drop(stay);
        // The answer is on its way, so the others go first.
        open.extend((0..3).map(|_| guests.enter()));
        assert!(!gone(&mut open).contains(&0));
        open.push(guests.enter());
        assert!(gone(&mut open).contains(&0));
    }
}
