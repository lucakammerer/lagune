mod demo;

use std::{
    env,
    io::{self, Read, Write},
    net::TcpStream,
    path::Path,
    process::ExitCode,
    time::Duration,
};

use server::{Accounts, Error};

const USAGE: &str = "\
usage: lagune-server create <folder> <account>
           Reads the password from the standard input.
       lagune-server serve <folder> <address> [<days>]
           The address is for example 127.0.0.1:8000. Passwords and files are not encrypted on the
           way, so let nobody but a proxy with TLS on the same computer reach it. That one must not
           limit the size of a request or the time until an answer.
           Every version of a file stays for ever, unless you give the number of days after which a
           version that was replaced or deleted may go. It takes 30 days more until it is gone.
       lagune-server demo <folder> <address> <files>
           Serves one account with made-up files, see Dockerfile. If the folder is empty, it makes the
           account first, with the name and the password from LAGUNE_ACCOUNT and LAGUNE_PASSWORD. If
           only something else is in there, it does not start. Here nobody but the proxy may reach the
           address, because that one says who tries to sign in.
       lagune-server health <address>
           Fails if the server there does not answer or cannot read its database.";

fn main() -> ExitCode {
    let args: Vec<_> = env::args().skip(1).collect();
    let args: Vec<_> = args.iter().map(String::as_str).collect();
    let result = match args[..] {
        ["create", folder, name] => create(folder.as_ref(), name),
        ["serve", folder, address] => serve(folder, address, None),
        ["serve", folder, address, days] if let Ok(days) = days.parse() => {
            serve(folder, address, Some(days))
        }
        ["demo", folder, address, files] => demo(folder, address, files),
        ["health", address] => health(address),
        _ => {
            eprintln!("{USAGE}");
            return ExitCode::FAILURE;
        }
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(Error::Storage(error)) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
        Err(error) => {
            eprintln!("{error:?}");
            ExitCode::FAILURE
        }
    }
}

fn serve(folder: &str, address: &str, days: Option<u32>) -> Result<(), Error> {
    server::serve(Accounts::open(folder.as_ref())?, address, days)
}

fn create(folder: &Path, name: &str) -> Result<(), Error> {
    let mut password = String::new();
    io::stdin().read_line(&mut password)?;
    let password = password.trim_end_matches(['\r', '\n']);
    if password.is_empty() {
        return Err(io::Error::other("no password").into());
    }
    Accounts::open(folder)?.create(name, password)
}

fn demo(folder: &str, address: &str, files: &str) -> Result<(), Error> {
    let [name, password] = ["ACCOUNT", "PASSWORD"].map(variable);
    let accounts = demo::open(folder.as_ref(), files.as_ref(), &name, &password)?;
    server::serve_the_internet(accounts, address, None)
}

/// `LAGUNE_` and this name, or with `CLOUD_`, the start it had before, if that is not set.
fn variable(name: &str) -> String {
    let value = |start: &str| env::var(format!("{start}_{name}"));
    value("LAGUNE")
        .or_else(|_| value("CLOUD"))
        .unwrap_or_default()
}

/// The image has no other program that could ask.
fn health(address: &str) -> Result<(), Error> {
    let mut stream = TcpStream::connect(address)?;
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    stream.write_all(b"GET /health HTTP/1.1\r\nhost: health\r\nconnection: close\r\n\r\n")?;
    let mut answer = [0; 12];
    stream.read_exact(&mut answer)?;
    if answer == *b"HTTP/1.1 200" {
        Ok(())
    } else {
        Err(io::Error::other(String::from_utf8_lossy(&answer)).into())
    }
}
