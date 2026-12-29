mod start;

use std::{
    env,
    io::{self, Read, Write},
    net::TcpStream,
    path::{Path, PathBuf},
    process::ExitCode,
    time::Duration,
};

use server::{Accounts, Error, Limits, SHORTEST_PASSWORD, Space};

const USAGE: &str = "\
usage: lagune-server start <folder> <address> [<days>]
           Serves the accounts in the folder. If it is empty, it makes the first one, with the name and
           the password from LAGUNE_ACCOUNT and LAGUNE_PASSWORD. If only something else is in there, it
           does not start.
           The address is for example 127.0.0.1:8000. Passwords and files are not encrypted on the
           way, so let nobody but you on this computer or a proxy with TLS reach it. The proxy says who
           tries to sign in, and must not limit the size of a request or the time until an answer.
           Every version of a file stays for ever, unless you give the number of days after which a
           version that was replaced or deleted may go. It takes 30 days more until it is gone.
           No upload leaves less than LAGUNE_KEEP_FREE_MB free on the disk, or 1024 without it.
           Who tries to sign in is the last address in x-forwarded-for. Behind two proxies, name the
           header of the first one in LAGUNE_ADDRESS_HEADER, for example cf-connecting-ip. Whoever
           reaches the second one past it can make that up.
       lagune-server create <folder> <account>
           Adds an account. Reads the password from the standard input. It needs 12 characters.
       lagune-server password <folder> <account> [all]
           Reads a new password for it from the standard input, and signs out all its browsers. With
           all, it also signs out all computers that sync. Otherwise they stay signed in. The server
           may be running. A second factor stays on, and then it says so.
       lagune-server second-factor-off <folder> <account>
           Turns off its second factor without a code, for somebody who has lost the phone and the
           codes for an emergency, or if somebody else has turned it on. Then the password is enough
           again, and stays as it is. The server may be running.
       lagune-server backup <folder> <backup>
           Copies all accounts into the folder <backup>, which has to be there, with every version that
           the server still has. It may be running. If there is a backup in it already, only what is new
           is copied, and it is of now after that. It is whole at any time, also if this is stopped.
       lagune-server verify <folder>
           Reads everything in the folder of a server or in a backup, and names every version of a file
           that is not whole any more. Changes nothing in them. The server may be running.
       lagune-server serve <folder> <address> [<days>]
           Like start, but it makes no account and does not count how often somebody tries to sign in.
           The accounts are right in this folder, where create puts them.
       lagune-server site <folder> <address>
           Serves the website and the demo for everybody. The folder is for the copies of its visitors,
           and must have no accounts.
       lagune-server health <address>
           Fails if the server there does not answer or cannot read its database.";

fn main() -> ExitCode {
    let args: Vec<_> = env::args().skip(1).collect();
    let args: Vec<_> = args.iter().map(String::as_str).collect();
    let result = match args[..] {
        ["start", folder, address] => start(folder, address, None),
        ["start", folder, address, days] if let Ok(days) = days.parse() => {
            start(folder, address, Some(days))
        }
        ["create", folder, name] => create(folder.as_ref(), name),
        ["password", folder, name] => password(folder.as_ref(), name, false),
        ["password", folder, name, "all"] => password(folder.as_ref(), name, true),
        ["second-factor-off", folder, name] => second_factor_off(folder.as_ref(), name),
        ["backup", folder, copy] => backup(folder.as_ref(), copy.as_ref()),
        ["verify", folder] => verify(folder.as_ref()),
        ["serve", folder, address] => serve(folder, address, None),
        ["serve", folder, address, days] if let Ok(days) = days.parse() => {
            serve(folder, address, Some(days))
        }
        ["site", folder, address] => site(folder, address),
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

fn start(folder: &str, address: &str, days: Option<u32>) -> Result<(), Error> {
    let [name, password] = ["ACCOUNT", "PASSWORD"].map(variable);
    let space = space(folder)?;
    believe()?;
    let accounts = start::open(folder.as_ref(), &name, &password)?.with_space(space);
    server::serve_the_internet(accounts, address, days)
}

fn serve(folder: &str, address: &str, days: Option<u32>) -> Result<(), Error> {
    let accounts = Accounts::open(folder.as_ref())?.with_space(space(folder)?);
    server::serve(accounts, address, days)
}

fn site(folder: &str, address: &str) -> Result<(), Error> {
    let space = space(folder)?;
    believe()?;
    server::serve_site(
        folder.as_ref(),
        address,
        Limits::default(),
        space,
        |address| println!("listening on {address}"),
    )
}

fn believe() -> io::Result<()> {
    match &*variable("ADDRESS_HEADER") {
        "" => Ok(()),
        header => server::believe(header).map_err(|error| {
            io::Error::other(format!("LAGUNE_ADDRESS_HEADER is no header: {error}"))
        }),
    }
}

/// What has to stay free on the disk with `folder`.
fn space(folder: &str) -> Result<Space, Error> {
    let megabytes: u64 = match &*variable("KEEP_FREE_MB") {
        "" => 1024,
        text => text
            .parse()
            .map_err(|_| io::Error::other(format!("LAGUNE_KEEP_FREE_MB is no number: {text}")))?,
    };
    let bytes = u64::saturating_mul(megabytes, 1024 * 1024);
    Ok(Space::new(folder.into(), bytes))
}

fn create(folder: &Path, name: &str) -> Result<(), Error> {
    let password = read_new_password()?;
    Accounts::open(folder)?.create(name, &password)
}

fn password(folder: &Path, name: &str, with_devices: bool) -> Result<(), Error> {
    let accounts = find(folder)?;
    let password = read_new_password()?;
    let accounts = Accounts::open(&accounts)?;
    if_there(accounts.set_password(name, &password, with_devices)?, name)?;
    if accounts.has_second_factor(name)? {
        let quote = if name.contains(' ') { "\"" } else { "" };
        eprintln!(
            "The new password is set. {name:?} also has a second factor, which is still on. If its phone \
             is lost, or if somebody else has turned it on, turn it off with\n\
             lagune-server second-factor-off {} {quote}{name}{quote}",
            folder.display()
        );
    }
    Ok(())
}

fn second_factor_off(folder: &Path, name: &str) -> Result<(), Error> {
    let is_there = Accounts::open(&find(folder)?)?.reset_second_factor(name)?;
    if_there(is_there, name)
}

fn find(folder: &Path) -> io::Result<PathBuf> {
    start::find(folder)?.ok_or_else(|| {
        let folder = folder.display();
        io::Error::other(format!("there are no accounts in {folder}"))
    })
}

fn if_there(is_there: bool, name: &str) -> Result<(), Error> {
    match is_there {
        true => Ok(()),
        false => Err(io::Error::other(format!("there is no account {name:?}")).into()),
    }
}

fn wrong(message: String) -> Error {
    io::Error::other(message).into()
}

fn find(folder: &Path) -> Result<PathBuf, Error> {
    let none = || wrong(format!("there are no accounts in {}", folder.display()));
    start::find(folder)?.ok_or_else(none)
}

fn backup(folder: &Path, copy: &Path) -> Result<(), Error> {
    let accounts = find(folder)?;
    let whole_path = |path: &Path| {
        let result = path.canonicalize();
        result.map_err(|error| wrong(format!("{}: {error}", path.display())))
    };
    let (from, to) = (whole_path(folder)?, whole_path(copy)?);
    if from.starts_with(&to) || to.starts_with(&from) {
        let (from, to) = (from.display(), to.display());
        let message = format!("{from} and {to} are not apart from each other");
        return Err(wrong(message));
    }
    // In the same place there, so that the backup is a folder for a server too.
    let place = accounts.strip_prefix(folder).unwrap_or(Path::new(""));
    let done = server::back_up(&accounts, &copy.join(place))?;
    let new = megabytes(done.bytes);
    println!("accounts in the backup: {}, new: {new}", done.accounts);
    if done.lost == 0 {
        return Ok(());
    }
    let message = format!(
        "{} files or versions are not whole in {} itself, and were not in the backup before. \
         `lagune-server verify` names them. Everything else is in the backup",
        done.lost,
        folder.display()
    );
    Err(wrong(message))
}

fn verify(folder: &Path) -> Result<(), Error> {
    let read = server::verify(&find(folder)?, |problem| println!("{problem}"))?;
    let bytes = megabytes(read.bytes);
    println!("accounts: {}, read: {bytes}", read.accounts);
    match read.problems {
        0 => Ok(()),
        problems => Err(wrong(format!("problems found: {problems}"))),
    }
}

fn megabytes(bytes: u64) -> String {
    format!("{} MB", bytes.div_ceil(1_000_000))
}

fn read_new_password() -> io::Result<String> {
    let mut password = String::new();
    io::stdin().read_line(&mut password)?;
    let password = password.trim_end_matches(['\r', '\n']);
    if password.chars().count() < SHORTEST_PASSWORD {
        let message = format!("the password has less than {SHORTEST_PASSWORD} characters");
        return Err(io::Error::other(message));
    }
    Ok(password.into())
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
