//! The connections of the server, which do not last for whoever only keeps them open.

use std::{
    io::{self, ErrorKind, IoSlice},
    pin::Pin,
    task::{Context, Poll, ready},
    time::Duration,
};

use axum::Router;
use hyper::server::conn::http1;
use hyper_util::{
    rt::{TokioIo, TokioTimer},
    service::TowerToHyperService,
};
use tokio::{
    io::{AsyncRead, AsyncWrite, ReadBuf},
    net::{TcpListener, TcpStream},
    time::{Sleep, sleep},
};

/// How long the head of a request may take, also the first byte of the next one. Longer than proxies keep a
/// connection that nobody needs (Traefik 90 seconds), or they would send something on one that ends.
pub const HEAD: Duration = Duration::from_secs(120);

/// How much of it `hyper` reads before it refuses, in bytes. What comes together with the end of that counts
/// too, so a head of twice this can pass. By itself it would take 400 KB from anybody.
const LONGEST_HEAD: usize = 32 * 1024;

/// What the system keeps of an answer for one connection of the demo, in bytes. By itself it takes up to 4 MB
/// for a reader that is slow, and a container has to count that as its own memory.
const UNSENT: usize = 256 * 1024;

/// Answers for ever. `answer` is how long a whole answer may take from its first byte on, if there is a
/// limit.
pub async fn serve(
    listener: TcpListener,
    router: Router,
    head: Duration,
    answer: Option<Duration>,
) -> io::Result<()> {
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
        let service = TowerToHyperService::new(router.clone());
        let connection = http.serve_connection(TokioIo::new(stream), service);
        // If it breaks off, nobody is there who could be told.
        tokio::spawn(async move { drop(connection.await) });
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
