//! How a device reaches the server: only with TLS, unless it is on the same computer, and only as long
//! as the other side is alive.

use std::{
    io::{self, ErrorKind, Read, Write},
    net::{SocketAddr, TcpStream},
    time::Duration,
};

use socket2::{SockRef, TcpKeepalive};
use ureq::{
    Agent, Error,
    tls::{RootCerts, TlsConfig},
    unversioned::{
        resolver::DefaultResolver,
        transport::{
            Buffers, ConnectionDetails, Connector, LazyBuffers, NextTimeout, RustlsConnector,
            Transport,
        },
    },
};

use crate::pulse::{beat, wait};

/// How long the other computer may be silent. This is about the system there, not about the server,
/// which may take as long as it needs for an answer.
const SILENCE: Duration = Duration::from_secs(30);

/// `patience` is for the whole answer.
pub fn agent(patience: Option<Duration>) -> Agent {
    let tls = TlsConfig::builder().root_certs(RootCerts::PlatformVerifier);
    let config = Agent::config_builder()
        .tls_config(tls.build())
        .timeout_connect(Some(SILENCE))
        .timeout_global(patience)
        // Nobody else may get the password or the token.
        .max_redirects(0)
        .proxy(None)
        // What it means is ours to say.
        .http_status_as_error(false)
        .build();
    let connector = ().chain(Tcp).chain(RustlsConnector::default());
    Agent::with_parts(config, connector, DefaultResolver::default())
}

/// In place of the one of `ureq`, which does not let others change the settings of its sockets.
#[derive(Debug)]
struct Tcp;

impl<In: Transport> Connector<In> for Tcp {
    type Out = Socket;

    fn connect(&self, details: &ConnectionDetails, _: Option<In>) -> Result<Option<Socket>, Error> {
        let is_here = |address: &SocketAddr| address.ip().to_canonical().is_loopback();
        if !details.needs_tls() && !details.addrs.iter().all(is_here) {
            let message = "without TLS (https), everyone on the way could read what is sent";
            return Err(io::Error::new(ErrorKind::InvalidInput, message).into());
        }
        let config = details.config;
        Ok(Some(Socket {
            stream: connect(&details.addrs)?,
            buffers: LazyBuffers::new(config.input_buffer_size(), config.output_buffer_size()),
        }))
    }
}

/// To the first address that answers.
fn connect(addresses: &[SocketAddr]) -> io::Result<TcpStream> {
    let mut result = Err(ErrorKind::AddrNotAvailable.into());
    for address in addresses {
        result = TcpStream::connect_timeout(address, SILENCE / addresses.len() as u32);
        if result.is_ok() {
            break;
        }
    }
    let stream = result?;
    stream.set_nodelay(true)?;
    let socket = SockRef::from(&stream);
    // The first is for what was sent and never arrived. If nothing is on the way, the system asks
    // the other one from time to time whether it is still there. macOS decides itself how long it tries to
    // send something, because no safe function can say that there.
    #[cfg(target_os = "linux")]
    socket.set_tcp_user_timeout(Some(SILENCE))?;
    let interval = SILENCE / 3;
    let keepalive = TcpKeepalive::new().with_time(interval);
    socket.set_tcp_keepalive(&keepalive.with_interval(interval))?;
    Ok(stream)
}

#[derive(Debug)]
struct Socket {
    stream: TcpStream,
    buffers: LazyBuffers,
}

impl Transport for Socket {
    fn buffers(&mut self) -> &mut dyn Buffers {
        &mut self.buffers
    }

    /// The system ends this if nothing arrives there, so it needs no other limit.
    fn transmit_output(&mut self, amount: usize, _: NextTimeout) -> Result<(), Error> {
        self.stream.write_all(&self.buffers.output()[..amount])?;
        beat();
        Ok(())
    }

    /// There is a limit only while both agree on a key, or if somebody waits for the answer.
    fn await_input(&mut self, timeout: NextTimeout) -> Result<bool, Error> {
        // Every read would get another second otherwise, and a server could go on like that for hours.
        if timeout.after.is_zero() {
            return Err(Error::Timeout(timeout.reason));
        }
        self.stream
            .set_read_timeout(timeout.not_zero().map(|time| *time))?;
        let len = wait(|| self.stream.read(self.buffers.input_append_buf()));
        let len = len.map_err(|error| match error.kind() {
            ErrorKind::WouldBlock => Error::Timeout(timeout.reason),
            _ => error.into(),
        })?;
        self.buffers.input_appended(len);
        Ok(len > 0)
    }

    /// Asked before the next request. There is nothing to read then, unless the other side hung up.
    fn is_open(&mut self) -> bool {
        let is_silent = |stream: &TcpStream| {
            stream.set_nonblocking(true)?;
            let result = stream.peek(&mut [0]);
            stream.set_nonblocking(false)?;
            Ok::<_, io::Error>(result.is_err_and(|error| error.kind() == ErrorKind::WouldBlock))
        };
        is_silent(&self.stream).unwrap_or(false)
    }
}
