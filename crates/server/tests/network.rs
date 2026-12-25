mod common;

use std::{
    env,
    ffi::OsStr,
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    path::Path,
    process::{Command, Stdio},
    sync::{Arc, mpsc},
    thread,
    time::{Duration, Instant},
};

use blake3::Hash;
use client::{Error, Remote};
use common::{PASSWORD, Process, create_account, empty_folder, spawn};
use engine::{Content, FileId, Kind, Op};
use protocol::Refusal;
use rcgen::{CertifiedKey, KeyPair, generate_simple_self_signed};
use tokio::{io::copy_bidirectional, net, runtime::Runtime};
use tokio_rustls::{
    TlsAcceptor,
    rustls::{ServerConfig, crypto::aws_lc_rs, pki_types::PrivateKeyDer},
};

fn is_denied<T>(result: Result<T, Error>) -> bool {
    matches!(result, Err(Error::Refused(Refusal::Denied)))
}

/// Only the beginning of a request, as over a slow line.
fn start_sending(address: &str, token: &str, sent: &[u8], len: usize) -> TcpStream {
    let mut stream = TcpStream::connect(address).unwrap();
    let head = format!(
        "POST /put HTTP/1.1\r\nHost: {address}\r\nAuthorization: Bearer {token}\r\n\
         Content-Length: {len}\r\n\r\n"
    );
    stream.write_all(head.as_bytes()).unwrap();
    stream.write_all(sent).unwrap();
    stream
}

/// First its bytes are on the way, then the server reads all of them again to verify them. Both can
/// take minutes, also for the other devices of the same account.
#[test]
fn others_get_answers_while_one_sends_a_large_file() {
    let folder = empty_folder("large");
    create_account(&folder, "ada");
    create_account(&folder, "bob");
    let process = Process::start(&folder);
    let url = process.url();
    let [(_, token), (_, same), (_, other)] =
        ["ada", "ada", "bob"].map(|name| client::login(&url, name, PASSWORD, "laptop").unwrap());

    let chunk = vec![7; 4 * 1024 * 1024];
    let hex = Hash::from_bytes(token).to_string();
    let half = start_sending(&process.address, &hex, &chunk[..1024 * 1024], chunk.len());

    let sender = Remote::new(&url, &token);
    let chunks = vec![sender.put(&chunk).unwrap(); 32];
    let content = Content(blake3::hash(&chunk.repeat(chunks.len())).into());
    let op = Op::Create {
        id: FileId(1),
        parent: FileId::ROOT,
        name: "large".into(),
        kind: Kind::File(content),
    };
    let start = Instant::now();
    let sending = thread::spawn(move || {
        let entries = sender.sync(1, 0, &vec![(op, chunks)]).unwrap();
        assert_eq!(entries.len(), 1);
        start.elapsed()
    });
    let others = [same, other].map(|token| Remote::new(&url, &token));
    let mut longest = Duration::ZERO;
    let mut number = 0;
    while !sending.is_finished() {
        number += 1;
        for other in &others {
            let start = Instant::now();
            other.sync(number, 0, &Vec::new()).unwrap();
            longest = longest.max(start.elapsed());
        }
    }
    let whole = sending.join().unwrap();
    assert!(longest < whole / 4, "waited {longest:?} of {whole:?}");
    drop(half);
}

#[test]
fn only_a_device_that_is_logged_in_gets_an_answer() {
    let folder = empty_folder("denied");
    create_account(&folder, "ada");
    let process = Process::start(&folder);
    let url = process.url();
    assert!(is_denied(client::login(&url, "ada", "password", "laptop")));
    assert!(is_denied(client::login(&url, "bob", PASSWORD, "laptop")));
    let [(_, phone), (stolen, token)] =
        ["phone", "laptop"].map(|device| client::login(&url, "ada", PASSWORD, device).unwrap());
    let laptop = Remote::new(&url, &token);
    let hash = laptop.put(b"bytes").unwrap();

    let phone = Remote::new(&url, &phone);
    let names = |devices: Vec<(i64, String)>| devices.into_iter().map(|(_, name)| name);
    assert!(names(phone.devices().unwrap()).eq(["laptop", "phone"]));
    phone.revoke(stolen).unwrap();
    assert!(names(phone.devices().unwrap()).eq(["phone"]));

    for denied in [laptop, Remote::new(&url, &[0; 32])] {
        // The server hangs up in the middle of this, so the device learns the reason only when it
        // asks again.
        denied.put(&vec![0; 4 * 1024 * 1024]).unwrap_err();
        assert!(is_denied(denied.sync(1, 0, &Vec::new())));
        assert!(is_denied(denied.put(b"bytes")));
        assert!(is_denied(denied.get(&hash)));
        assert!(is_denied(denied.chunks(Content(hash.into()))));
        assert!(is_denied(denied.devices()));
        assert!(is_denied(denied.revoke(stolen)));
    }
    assert_eq!(phone.get(&hash).unwrap(), b"bytes");
}

/// Otherwise anybody could fill the memory of the server.
#[test]
fn a_stranger_is_denied_before_the_server_reads_what_they_send() {
    let folder = empty_folder("stranger");
    let process = Process::start(&folder);
    for token in ["", "no hash", &"0".repeat(64)] {
        let mut stream = start_sending(&process.address, token, b"", 1 << 40);
        let timeout = Some(Duration::from_secs(60));
        stream.set_read_timeout(timeout).unwrap();
        let mut answer = Vec::new();
        stream.read_to_end(&mut answer).unwrap();
        let denied = protocol::encode(&Err::<(), _>(Refusal::Denied));
        assert!(answer.ends_with(&denied), "{answer:?}");
    }
}

/// A wrong address, or a hotel that wants to show a page first. What it says must not count as an
/// answer.
#[test]
fn only_the_server_can_answer() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let pages = [
        "200 OK\r\nContent-Length: 0\r\n\r\n",
        "200 OK\r\nContent-Length: 13\r\n\r\n<html></html>",
        "302 Found\r\nLocation: /other\r\nContent-Length: 0\r\n\r\n",
        // The right answer, but with something behind it.
        "200 OK\r\nContent-Length: 2\r\n\r\n\0\0",
        // The right answer, but not all of it.
        "200 OK\r\nContent-Length: 2\r\n\r\n\0",
    ];
    let hotel = thread::spawn(move || {
        for page in pages {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = [0; 4096];
            assert!(stream.read(&mut request).unwrap() > 0);
            let answer = format!(
                "HTTP/1.1 {}",
                page.replacen("\r\n", "\r\nConnection: close\r\n", 1)
            );
            stream.write_all(answer.as_bytes()).unwrap();
        }
    });
    for page in pages {
        let result = Remote::new(&url, &[0; 32]).revoke(1);
        assert!(matches!(result, Err(Error::Failed(_))), "{page} {result:?}");
    }
    hotel.join().unwrap();
}

/// A server that can have so many open files. Usually it is 1,024.
fn start_with_files(folder: &Path, limit: usize) -> Process {
    let mut command = Command::new("sh");
    command.args(["-c", &format!("ulimit -n {limit} && exec \"$@\""), "sh"]);
    command.args([env!("CARGO_BIN_EXE_server"), "serve"]);
    command.arg(folder).arg("127.0.0.1:0");
    let mut child = spawn(command.stdout(Stdio::piped()));
    let mut line = String::new();
    let stdout = child.stdout.take().unwrap();
    BufReader::new(stdout).read_line(&mut line).unwrap();
    let address = line.trim_end().strip_prefix("listening on ").unwrap();
    Process {
        child,
        address: address.into(),
    }
}

/// Every connection is an open file of the server, and it can only have so many. After that it
/// accepts nobody and cannot open a chunk either. No password is needed for that. Half of the
/// strangers never say all of it, the others wait until their password is hashed.
#[test]
#[ignore = "strangers have no limit yet, see read-server-1"]
fn strangers_lock_nobody_out() {
    let folder = empty_folder("silent");
    create_account(&folder, "ada");
    let process = start_with_files(&folder, 64);
    let url = process.url();
    let (_, token) = client::login(&url, "ada", PASSWORD, "laptop").unwrap();
    let connected = Remote::new(&url, &token);
    connected.put(b"bytes").unwrap();

    let login = protocol::encode(&("ada", "wrong", "stranger"));
    let strangers = (0..100).map(|number| {
        let mut stream = TcpStream::connect(&process.address).unwrap();
        let head = format!(
            "POST /login HTTP/1.1\r\nHost: cloud\r\nContent-Length: {}\r\n\r\n",
            login.len()
        );
        let len = login.len() - number % 2;
        stream.write_all(head.as_bytes()).unwrap();
        stream.write_all(&login[..len]).unwrap();
        stream
    });
    let strangers: Vec<_> = strangers.collect();
    // Until the server has accepted as many as it can.
    thread::sleep(Duration::from_secs(2));

    let new = Remote::new(&url, &token);
    for (who, device) in [("connected", connected), ("new", new)] {
        // In a thread, because a device that is not accepted waits without end.
        let (sender, answer) = mpsc::channel();
        thread::spawn(move || sender.send(device.put(b"bytes")));
        let answer = answer.recv_timeout(Duration::from_secs(10));
        assert!(matches!(answer, Ok(Ok(_))), "{who}: {answer:?}");
    }
    drop(strangers);
}

/// Replaces the only chunk of the only account by a pipe. Whoever reads it waits until somebody
/// writes into it. So a test knows how far the server is, and nothing takes long.
fn make_pipe(folder: &Path, chunk: &Hash) -> impl AsRef<Path> {
    let name = chunk.to_string();
    let mut entries = fs::read_dir(folder).unwrap();
    let account = entries.find_map(|entry| {
        let path = entry.unwrap().path();
        path.is_dir().then_some(path)
    });
    let pipe = account.unwrap().join(&name[..2]).join(name);
    fs::remove_file(&pipe).unwrap();
    let mut command = Command::new("mkfifo");
    assert!(spawn(command.arg(&pipe)).wait().unwrap().success());
    pipe
}

/// A thief can send a file that has the same chunk any number of times. To name it takes 32 bytes, to
/// read it again up to 4 MiB. So they could keep the server busy for hours, also after the owner has
/// revoked the device.
#[test]
fn the_work_for_a_device_ends_when_it_is_revoked() {
    let folder = empty_folder("endless");
    create_account(&folder, "ada");
    let process = Process::start(&folder);
    let url = process.url();
    let [(_, phone), (stolen, token)] =
        ["phone", "laptop"].map(|device| client::login(&url, "ada", PASSWORD, device).unwrap());
    let [phone, laptop] = [phone, token].map(|token| Remote::new(&url, &token));
    let chunk = laptop.put(b"bytes").unwrap();
    let pipe = make_pipe(&folder, &chunk);
    let op = Op::Create {
        id: FileId(1),
        parent: FileId::ROOT,
        name: "endless".into(),
        kind: Kind::File(Content(blake3::hash(b"bytesbytes").into())),
    };
    let (sender, answer) = mpsc::channel();
    thread::spawn(move || sender.send(laptop.sync(1, 0, &vec![(op, vec![chunk; 2])])));

    // Waits until the server reads the first one.
    let mut writer = fs::File::options().write(true).open(pipe).unwrap();
    phone.revoke(stolen).unwrap();
    writer.write_all(b"bytes").unwrap();
    drop(writer);
    // Nobody writes the second one.
    let answer = answer.recv_timeout(Duration::from_secs(20));
    assert!(answer.is_ok(), "the server still reads");
    assert_eq!(phone.sync(1, 0, &Vec::new()).unwrap(), []);
}

/// Each request holds one of the threads that wait for the disk, and to revoke the device needs one
/// too.
#[test]
fn a_device_that_keeps_the_server_busy_can_be_revoked() {
    let folder = empty_folder("busy");
    create_account(&folder, "ada");
    // Each request is one, and the pipe that it waits for is another one.
    let process = start_with_files(&folder, 2048);
    let url = process.url();
    let [(_, phone), (stolen, token)] =
        ["phone", "laptop"].map(|device| client::login(&url, "ada", PASSWORD, device).unwrap());
    let chunk = Remote::new(&url, &token).put(b"bytes").unwrap();
    make_pipe(&folder, &chunk);
    let op = Op::Edit {
        id: FileId(1),
        content: Content(chunk.into()),
    };
    let question = protocol::encode(&(1i64, 0i64, vec![(op, vec![chunk])]));
    let head = format!(
        "POST /sync HTTP/1.1\r\nHost: cloud\r\nAuthorization: Bearer {}\r\n\
         Content-Length: {}\r\n\r\n",
        Hash::from_bytes(token),
        question.len()
    );
    // There are 512 threads.
    let requests = (0..600).map(|_| {
        let mut stream = TcpStream::connect(&process.address).unwrap();
        stream.write_all(head.as_bytes()).unwrap();
        stream.write_all(&question).unwrap();
        stream
    });
    let requests: Vec<_> = requests.collect();
    // Until as many of them as possible wait for the pipe.
    thread::sleep(Duration::from_secs(3));

    let (sender, answer) = mpsc::channel();
    thread::spawn(move || sender.send(Remote::new(&url, &phone).revoke(stolen)));
    let answer = answer.recv_timeout(Duration::from_secs(20));
    assert!(matches!(answer, Ok(Ok(()))), "{answer:?}");
    drop(requests);
}

/// Whether this is the process in which the test `name` should happen. If not, runs it in one of its
/// own with that variable, because those of this one cannot change while other tests run.
fn is_run_with(variable: &str, value: &OsStr, name: &str) -> bool {
    const INNER: &str = "NETWORK_TEST_INNER";
    if env::var_os(INNER).is_some() {
        return true;
    }
    let mut command = Command::new(env::current_exe().unwrap());
    command.args(["--exact", name, "--nocapture"]);
    let mut process = spawn(command.env(variable, value).env(INNER, "1"));
    assert!(process.wait().unwrap().success());
    false
}

/// Passes everything on to `address`, as Caddy does. Returns its own port.
fn start_tls_proxy(
    address: &str,
    CertifiedKey { cert, signing_key }: CertifiedKey<KeyPair>,
) -> u16 {
    let key = PrivateKeyDer::Pkcs8(signing_key.serialize_der().into());
    let config = ServerConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider()))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![cert.der().clone()], key)
        .unwrap();
    let acceptor = TlsAcceptor::from(Arc::new(config));
    let address = address.to_owned();
    let runtime = Runtime::new().unwrap();
    let listener = runtime.block_on(net::TcpListener::bind("127.0.0.1:0"));
    let listener = listener.unwrap();
    let port = listener.local_addr().unwrap().port();
    thread::spawn(move || {
        runtime.block_on(async {
            loop {
                let (stream, _) = listener.accept().await.unwrap();
                let (acceptor, address) = (acceptor.clone(), address.clone());
                tokio::spawn(async move {
                    // Fails if the device does not trust the certificate.
                    let mut device = acceptor.accept(stream).await?;
                    let mut server = net::TcpStream::connect(address).await?;
                    copy_bidirectional(&mut device, &mut server).await
                });
            }
        })
    });
    port
}

/// The user has added one certificate to those that the system trusts, as for an authority of their
/// own. Anybody else could be between the device and the server.
#[test]
fn a_device_reaches_the_server_through_a_proxy_that_the_system_trusts() {
    let trusted = Path::new(env!("CARGO_TARGET_TMPDIR")).join("trusted.pem");
    let name = "a_device_reaches_the_server_through_a_proxy_that_the_system_trusts";
    if !is_run_with("SSL_CERT_FILE", trusted.as_ref(), name) {
        return;
    }
    let certificate = || generate_simple_self_signed(["localhost".to_owned()]).unwrap();
    let folder = empty_folder("proxy");
    create_account(&folder, "ada");
    let process = Process::start(&folder);
    let ours = certificate();
    fs::write(trusted, ours.cert.pem()).unwrap();
    let port = start_tls_proxy(&process.address, ours);
    let other = start_tls_proxy(&process.address, certificate());

    let url = format!("https://localhost:{port}");
    let (number, token) = client::login(&url, "ada", PASSWORD, "laptop").unwrap();
    for wrong in [
        format!("https://localhost:{other}"),
        format!("https://127.0.0.1:{port}"),
    ] {
        let result = client::login(&wrong, "ada", PASSWORD, "wrong");
        assert!(
            matches!(result, Err(Error::Failed(_))),
            "{wrong} {result:?}"
        );
    }
    let laptop = Remote::new(&url, &token);
    let chunk = vec![7; 4 * 1024 * 1024];
    let hash = laptop.put(&chunk).unwrap();
    assert!(laptop.get(&hash).unwrap() == chunk);
    assert_eq!(laptop.devices().unwrap(), [(number, "laptop".into())]);
}

/// The system takes 0.0.0.0 for this computer, but it is no address of it. So it can stand for
/// another one here, which could not tell whether something was sent.
#[test]
fn nothing_is_sent_to_another_computer_without_tls() {
    let listener = TcpListener::bind("0.0.0.0:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let (sender, connections) = mpsc::channel();
    thread::spawn(move || listener.incoming().try_for_each(|_| sender.send(())));
    // Many systems have this variable for all programs. The proxy would get the password even if the
    // server is on this computer.
    let proxy = format!("http://0.0.0.0:{port}");
    let name = "nothing_is_sent_to_another_computer_without_tls";
    if is_run_with("ALL_PROXY", proxy.as_ref(), name) {
        for result in [
            client::login(&proxy, "ada", PASSWORD, "laptop").map(drop),
            Remote::new(&proxy, &[0; 32]).revoke(1),
        ] {
            assert!(matches!(result, Err(Error::Failed(_))), "{result:?}");
        }
        let folder = empty_folder("plain");
        create_account(&folder, "ada");
        let process = Process::start(&folder);
        client::login(&process.url(), "ada", PASSWORD, "laptop").unwrap();
    }
    assert!(connections.try_recv().is_err());
}

/// Another computer that is gone from one moment on, without a word. With the option `IP_MINTTL`, its
/// system drops everything that may have come over a router, and that includes what is sent here. In
/// Python, because our own code may not be `unsafe`.
const VANISHING: &str = r#"
import socket, sys
def vanish(socket_):
    socket_.setsockopt(socket.IPPROTO_IP, 21, 255)
when = sys.argv[1]
listener = socket.create_server(("127.0.0.1", 0))
if when == "connecting":
    vanish(listener)
print(listener.getsockname()[1], flush=True)
if when in ["sending", "waiting"]:
    stream, _ = listener.accept()
    request = stream.recv(4096)
    while when == "waiting" and not request.endswith(b"\r\n\r\n\x02"):
        request += stream.recv(4096)
    vanish(stream)
sys.stdin.read()
"#;

#[test]
fn a_device_gives_up_on_a_dead_connection() {
    let gives_up = |when: &str| {
        let mut command = Command::new("python3");
        command.args(["-c", VANISHING, when]);
        let mut other = spawn(command.stdin(Stdio::piped()).stdout(Stdio::piped()));
        let mut port = String::new();
        let mut stdout = BufReader::new(other.stdout.take().unwrap());
        stdout.read_line(&mut port).unwrap();
        // The other one accepts connections, but never says anything about a key.
        let scheme = if when == "agreeing on a key" {
            "https"
        } else {
            "http"
        };
        let remote = Remote::new(
            &format!("{scheme}://127.0.0.1:{}", port.trim_end()),
            &[0; 32],
        );
        let start = Instant::now();
        let result = if when == "sending" {
            remote.put(&vec![0; 1 << 26]).map(drop)
        } else {
            remote.revoke(1)
        };
        let time = start.elapsed();
        assert!(matches!(result, Err(Error::Failed(_))), "{when} {result:?}");
        // If it is faster, there was another reason.
        assert!(
            (20..60).contains(&time.as_secs()),
            "{when} {time:?} {result:?}"
        );
        drop(other.stdin.take());
        assert!(other.wait().unwrap().success());
    };
    thread::scope(|scope| {
        for when in ["connecting", "agreeing on a key", "sending", "waiting"] {
            scope.spawn(move || gives_up(when));
        }
    });
}

const DONE: &[u8] = b"HTTP/1.1 200 OK\r\nContent-Length: 1\r\n\r\n\0";

/// Accepts a connection and reads the request [`Remote::revoke`] of device 1.
fn accept_revoke(listener: &TcpListener) -> TcpStream {
    let (mut stream, _) = listener.accept().unwrap();
    let mut request = Vec::new();
    while !request.ends_with(b"\r\n\r\n\x02") {
        let mut bytes = [0; 4096];
        let len = stream.read(&mut bytes).unwrap();
        assert!(len > 0, "{request:?}");
        request.extend(&bytes[..len]);
    }
    stream
}

/// For example because the server was started again. The device cannot see that as an answer to its
/// next request, so it has to look before.
#[test]
fn a_device_connects_again_if_the_server_hung_up_between_two_requests() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let (sender, hung_up) = mpsc::channel();
    let server = thread::spawn(move || {
        for _ in 0..2 {
            accept_revoke(&listener).write_all(DONE).unwrap();
            sender.send(()).unwrap();
        }
    });
    let remote = Remote::new(&url, &[0; 32]);
    for _ in 0..2 {
        remote.revoke(1).unwrap();
        hung_up.recv().unwrap();
    }
    server.join().unwrap();
}

/// It has to read all of a large file again before it answers, which can take minutes. The device
/// would send the same request again and again if it gave up.
#[test]
fn a_device_waits_for_a_server_that_takes_its_time() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let server = thread::spawn(move || {
        let mut stream = accept_revoke(&listener);
        // Longer than it may take until a dead connection is noticed.
        thread::sleep(Duration::from_secs(65));
        stream.write_all(DONE).unwrap();
    });
    Remote::new(&url, &[0; 32]).revoke(1).unwrap();
    server.join().unwrap();
}
