use std::{
    env,
    fmt::Display,
    fs::{self, DirBuilder, File},
    io::{self, ErrorKind, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::{Path, PathBuf},
    process::ExitCode,
    time::Duration,
};

use blake3::Hash;
use client::{Device, Error, Pace, Remote};

const USAGE: &str = "\
usage: client login <url> <account> <device>
           Reads the password from the standard input. The device is a name by which you recognise
           this computer, for example laptop. Unless the server is on this computer, the address
           has to begin with https.
       client sync <folder>
           Keeps the folder the same as the server until it is stopped, which is safe at any time.
           It has to be the same folder every time, but it may have been moved.";

const PACE: Pace = Pace {
    scan: Duration::from_secs(10),
    verification: Duration::from_secs(24 * 60 * 60),
};

fn main() -> ExitCode {
    let args: Vec<_> = env::args_os().skip(1).collect();
    let texts: Vec<_> = args.iter().map(|arg| arg.to_str().unwrap_or("")).collect();
    let result = match texts[..] {
        ["login", url, account, device] => login(url, account, device),
        ["sync", _] => sync(args[1].as_ref()),
        _ => {
            say(USAGE);
            return ExitCode::FAILURE;
        }
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            say(error);
            ExitCode::FAILURE
        }
    }
}

/// Unlike `eprintln`, this does not end the program if nobody listens any more, or if the disk with the
/// log is full.
fn say(message: impl Display) {
    let _ = writeln!(io::stderr(), "{message}");
}

fn login(url: &str, account: &str, device: &str) -> Result<(), Error> {
    let folder = state_folder().map_err(Error::Disk)?;
    let path = folder.join("login");
    if path.exists() {
        let message = format!(
            "this computer is logged in already. To log in as a new device, delete {path:?} first. \
             Then every file that is both here and on the server is there twice"
        );
        return Err(Error::Disk(io::Error::new(
            ErrorKind::AlreadyExists,
            message,
        )));
    }
    let mut password = String::new();
    io::stdin().read_line(&mut password).map_err(Error::Disk)?;
    let password = password.trim_end_matches(['\r', '\n']);
    let url = url.trim_end_matches('/');
    let (number, token) = client::login(url, account, password, device)?;
    let login = format!("{url}\n{number}\n{}\n", Hash::from_bytes(token));
    store(&folder, &path, &login).map_err(Error::Disk)
}

/// Whole or not at all, also if the process is killed.
fn store(folder: &Path, path: &Path, login: &str) -> io::Result<()> {
    let unfinished = folder.join("unfinished login");
    let _ = fs::remove_file(&unfinished);
    let mut file = File::options()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&unfinished)?;
    file.write_all(login.as_bytes())?;
    file.sync_all()?;
    fs::rename(unfinished, path)?;
    storage::sync_folder(folder)
}

fn sync(folder: &Path) -> Result<(), Error> {
    let mut device = open(folder).map_err(Error::Disk)?;
    let mut said = String::new();
    // Only what is new, because it tries again and again.
    let error = device.keep_synced(&PACE, &mut |result| {
        let now = match result {
            Ok(()) => "synced".into(),
            Err(error) => format!("not everything is synced: {error}"),
        };
        if now != said {
            say(&now);
            said = now;
        }
    });
    Err(error)
}

fn open(folder: &Path) -> io::Result<Device> {
    let state = state_folder()?;
    let path = state.join("login");
    let login = fs::read_to_string(&path).map_err(|error| {
        let message = format!("cannot read {path:?}: {error}. Is this computer logged in?");
        io::Error::new(error.kind(), message)
    })?;
    let lines: Vec<_> = login.lines().collect();
    let damaged = || io::Error::new(ErrorKind::InvalidData, format!("{path:?} is damaged"));
    let [url, number, token] = lines[..] else {
        return Err(damaged());
    };
    let number: i64 = number.parse().map_err(|_| damaged())?;
    let token = Hash::from_hex(token).map_err(|_| damaged())?;
    // Another login may be one to another account, where nothing of the old state is true.
    let state = state.join(format!("{number}.sqlite"));
    Device::open(&state, folder, Remote::new(url, token.as_bytes()), number)
        .map_err(|error| io::Error::new(error.kind(), format!("cannot sync {folder:?}: {error}")))
}

/// Where the login and the state of the device are. Nobody else may look into it, because the token is
/// as good as the password.
fn state_folder() -> io::Result<PathBuf> {
    let set = env::var_os("XDG_STATE_HOME").map(PathBuf::from);
    let folder = set
        .filter(|path| path.is_absolute())
        .or_else(|| Some(env::home_dir()?.join(".local/state")))
        .ok_or_else(|| io::Error::new(ErrorKind::NotFound, "this user has no home folder"))?
        .join("cloud");
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&folder)?;
    Ok(folder)
}
