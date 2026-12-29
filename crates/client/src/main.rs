mod status;
mod token;

use std::{
    collections::HashMap,
    env,
    fmt::Display,
    fs::{self, DirBuilder, File},
    io::{self, ErrorKind, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::{Path, PathBuf},
    process::{self, ExitCode},
    thread,
    time::Duration,
};

use blake3::Hash;
use client::{Device, Error, Pace, Remote, Why};
use protocol::{RESTORED, Refusal, SignedIn};
use serde::Serialize;
use status::Status;
use token::Token;

const USAGE: &str = "\
usage: lagune check <folder> [--all]
           Says before the first sync what in the folder would stay behind, and what would be different
           on the server or on another computer. Names the largest of each kind, or all. Changes nothing,
           and needs neither a server nor an account. Reads all files, which can take long.
       lagune login <url> <account> <device>
           Reads the password from the standard input. The device is a name by which you recognise
           this computer, for example laptop. Unless the server is on this computer, the address
           has to begin with https. If the account has a second factor, it asks for the code and
           reads it from the next line.
       lagune sync <folder>
           Keeps the folder the same as the server until it is stopped, which is safe at any time.
           It has to be the same folder every time, but it may have been moved. With
           `--until-closed` it also stops when its standard input ends, so that it never outlives a
           program that started it.
       lagune status
           Says what is not synced, and why. With `--json` it says that for other programs, and
           what was synced last.
       lagune plan <folder>
           Says what a sync would do now, on the server and in the folder, but does nothing of it. Asks
           the server what others changed, also during a pause. Reads all files, which can take long.
       lagune versions <path>
           Lists what the server has of a file, the newest version first, also if it was deleted. The
           path begins in the synced folder, for example photos/cat.jpg.
       lagune deleted
           Lists the deleted files, the last one first, each with the number of its last version and
           the path where it was. `lagune restore` brings it back.
       lagune restore <path> <version>
           Brings one of these versions back, on all devices. What it replaces can be restored too.
           This computer gets it with the next sync. What was changed here and is not sent yet stays
           beside it.
       lagune pause
           Until `lagune resume`, nothing is sent and nothing in the folder is changed, also after a
           restart. What is on its way at that moment is still finished, but not the rest of a large
           file.
       lagune resume
           Ends the pause.
       lagune devices
           Lists the computers and browsers that are signed in to the account, each with its number.
       lagune sign-out [--offline]
           Signs this computer out. Its files stay, but nothing is synced any more. With `--offline`
           it does not ask the server, for example because that is gone for ever.
       lagune sign-out <number>
       lagune sign-out others
           Signs out another one, or all others. Reads the password of the account from the standard
           input.
With `--json` at the end, each of these also says for other programs why it has failed.";

const STILL_LISTED: &str =
    "The server still lists this computer. It can be signed out in the web app";

const PACE: Pace = Pace {
    scan: Duration::from_secs(10),
    verification: Duration::from_secs(24 * 60 * 60),
};

fn main() -> ExitCode {
    let mut args: Vec<_> = env::args_os().skip(1).collect();
    let is_json = args.pop_if(|arg| *arg == "--json").is_some();
    let texts: Vec<_> = args.iter().map(|arg| arg.to_str().unwrap_or("")).collect();
    let result = match texts[..] {
        ["check", _] => check(args[1].as_ref(), false),
        ["check", _, "--all"] => check(args[1].as_ref(), true),
        ["login", url, account, device] => login(url, account, device),
        ["sync", _] => sync(args[1].as_ref()),
        ["sync", _, "--until-closed"] => {
            thread::spawn(stop_when_closed);
            sync(args[1].as_ref())
        }
        ["plan", _] => plan(args[1].as_ref()),
        ["versions", path] if !path.is_empty() => versions(path),
        ["deleted"] => deleted(),
        ["restore", path, version] if let Ok(version) = version.parse() => restore(path, version),
        ["status"] => status(is_json).map_err(Error::Disk),
        ["pause"] => pause().map_err(Error::Disk),
        ["resume"] => resume().map_err(Error::Disk),
        ["devices"] => devices(),
        ["sign-out"] => sign_out(false),
        ["sign-out", "--offline"] => sign_out(true),
        ["sign-out", "others"] => sign_out_others(None),
        ["sign-out", device] if let Ok(device) = device.parse() => sign_out_others(Some(device)),
        _ => {
            say(USAGE);
            return ExitCode::FAILURE;
        }
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            if is_json {
                let _ = writeln!(io::stdout(), "{}", json(&Why::from(&error)));
            }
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

fn json(value: &impl Serialize) -> String {
    serde_json::to_string(value).expect("it has only texts and numbers")
}

fn check(folder: &Path, all: bool) -> Result<(), Error> {
    let text = client::check(folder, all).map_err(|error| {
        let message = format!("cannot check {folder:?}: {error}");
        Error::Disk(io::Error::new(error.kind(), message))
    })?;
    let written = io::stdout().write_all(text.as_bytes());
    written.map_err(Error::Disk)
}

fn login(url: &str, account: &str, device: &str) -> Result<(), Error> {
    let folder = state_folder().map_err(Error::Disk)?;
    let path = folder.join("login");
    if path.exists() {
        let message = "this computer is logged in already. To log in as a new device, run `lagune \
                       sign-out` first, with `--offline` if its server is gone. Then every file that is \
                       both here and on the server is there twice";
        return Err(Error::Disk(io::Error::new(
            ErrorKind::AlreadyExists,
            message,
        )));
    }
    let password = read_line().map_err(Error::Disk)?;
    let url = url.trim_end_matches('/');
    let mut answer = client::login(url, account, &password, device);
    if let Err(Error::CodeNeeded) = answer {
        say("code from the app on your phone, or one for an emergency:");
        let code = read_line().map_err(Error::Disk)?;
        if !code.trim().is_empty() {
            answer = client::login_with_code(url, account, &password, device, &code);
        }
    }
    let explain = |error| if_denied(error, "the account or the password is wrong");
    let (number, token) = answer.map_err(explain)?;
    let kept = Token::keep(Hash::from_bytes(token)).inspect_err(|_| {
        // Nobody can use that login any more.
        let _ = Remote::new(url, &token).impatient().revoke(number);
    })?;
    let login = format!("{url}\n{number}\n{kept}\n");
    store(&folder, &path, &login).map_err(Error::Disk)
}

fn read_line() -> io::Result<String> {
    let mut line = String::new();
    io::stdin().read_line(&mut line)?;
    Ok(line.trim_end_matches(['\r', '\n']).into())
}

/// Says `reason` if the server denies something because of a password, and not because this computer is
/// signed out.
fn if_denied(error: Error, reason: &'static str) -> Error {
    match error {
        Error::Refused(Refusal::Denied) => Error::WrongPassword(reason),
        error => error,
    }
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

/// However the program ends that holds the other side, this one does too. That is as safe as `kill -9`.
fn stop_when_closed() {
    let _ = io::copy(&mut io::stdin(), &mut io::sink());
    process::exit(0)
}

fn sync(folder: &Path) -> Result<(), Error> {
    let state = state_folder().map_err(Error::Disk)?;
    let login = Login::read(&state).map_err(Error::Disk)?;
    let server = login.server()?.paused_by(status::pause(&state));
    if client::running(&state).map_err(Error::Disk)?.is_none() {
        // There is nothing before the first one, or it is from an earlier version.
        let _ = status::begin(&state, login.number);
    }
    let asked = server.clone().impatient();
    let device = Device::open(&login.state(&state), folder, server, login.number);
    let mut device = device.map_err(|error| {
        let message = format!("cannot sync {folder:?}: {error}");
        Error::Disk(io::Error::new(error.kind(), message))
    })?;
    let mut status = Status::new(&state, login.number, folder);
    thread::spawn(move || client::watch(|| asked.is_there(), || status::go_on(&state)));
    let mut said = String::new();
    let error = device.keep_synced(&PACE, &mut |device, result| {
        status.update(device, result);
        let Some(result) = result else {
            return;
        };
        // Only what is new, because it tries again and again.
        let now = match result {
            Ok(()) => "synced".into(),
            Err(Error::Paused) => Error::Paused.to_string(),
            Err(error) => format!("not everything is synced: {error}"),
        };
        if now != said {
            say(&now);
            said = now;
        }
    });
    Err(error)
}

fn plan(folder: &Path) -> Result<(), Error> {
    let state = state_folder().map_err(Error::Disk)?;
    let login = Login::read(&state).map_err(Error::Disk)?;
    let path = login.state(&state);
    let plan = Device::plan_only(&path, folder, login.server()?, login.number)?;
    let written = io::stdout().write_all(plan.to_string().as_bytes());
    written.map_err(Error::Disk)
}

fn versions(path: &str) -> Result<(), Error> {
    let state = state_folder().map_err(Error::Disk)?;
    let server = Login::read(&state).map_err(Error::Disk)?.server()?;
    let versions = server.versions(path)?;
    if versions.is_empty() {
        let message = format!("the server never had a file {path:?}");
        return Err(Error::Disk(io::Error::new(ErrorKind::NotFound, message)));
    }
    let devices = server.devices()?.into_iter().collect();
    let mut text = String::new();
    for version in versions {
        let origin = origin(version.age, version.device, &devices);
        let current = if version.is_current {
            ", as it is now"
        } else {
            ""
        };
        text += &format!("{}: {origin}{current}\n", version.number);
    }
    let written = io::stdout().write_all(text.as_bytes());
    written.map_err(Error::Disk)
}

fn deleted() -> Result<(), Error> {
    let state = state_folder().map_err(Error::Disk)?;
    let server = Login::read(&state).map_err(Error::Disk)?.server()?;
    let files = server.deleted()?;
    let devices = server.devices()?.into_iter().collect();
    let mut text = String::new();
    for file in files {
        let origin = origin(file.age, file.device, &devices);
        text += &format!("{}: {:?}, deleted {origin}\n", file.version, file.path);
    }
    let written = io::stdout().write_all(text.as_bytes());
    written.map_err(Error::Disk)
}

/// When something happened.
fn when(age: Option<u64>) -> String {
    let age = age.map(Duration::from_secs);
    age.map_or("nobody knows when".into(), |age| {
        format!("{} ago", status::in_words(age))
    })
}

/// When something happened, and which device did it.
fn origin(age: Option<u64>, device: i64, devices: &HashMap<i64, String>) -> String {
    let age = when(age);
    match devices.get(&device) {
        _ if device == RESTORED => format!("{age}, restored"),
        Some(name) => format!("{age}, from {name:?}"),
        None => format!("{age}, from a device that was revoked"),
    }
}

fn restore(path: &str, version: i64) -> Result<(), Error> {
    let state = state_folder().map_err(Error::Disk)?;
    let login = Login::read(&state).map_err(Error::Disk)?;
    let server = login.server()?.paused_by(status::pause(&state));
    server.restore(path, version).map_err(|error| {
        let reason = match error {
            Error::Refused(Refusal::Op(engine::Error::NotFound)) => {
                "there is no such version, see `lagune versions`"
            }
            Error::Refused(Refusal::Op(engine::Error::NameTaken)) => "there is a folder now",
            Error::Refused(Refusal::Op(engine::Error::ParentNotAFolder)) => {
                "there is a file now where its folder was"
            }
            Error::Refused(Refusal::Missing(_)) => "the server has lost this version",
            error => return error,
        };
        Error::Disk(io::Error::other(format!(
            "cannot restore {path:?}: {reason}"
        )))
    })
}

fn status(is_json: bool) -> io::Result<()> {
    let state = state_folder()?;
    let status = if is_json {
        let login = match Login::read(&state) {
            Err(error) if error.kind() == ErrorKind::NotFound => None,
            login => Some(login?),
        };
        let login = login.as_ref().map(|login| (login.number, &*login.url));
        json(&status::read_all(&state, login)?) + "\n"
    } else {
        status::read(&state, Login::read(&state)?.number)?
    };
    io::stdout().write_all(status.as_bytes())
}

fn pause() -> io::Result<()> {
    let state = state_folder()?;
    File::create(status::pause(&state))?;
    storage::sync_folder(&state)
}

fn resume() -> io::Result<()> {
    let state = state_folder()?;
    match fs::remove_file(status::pause(&state)) {
        Err(error) if error.kind() != ErrorKind::NotFound => Err(error),
        _ => storage::sync_folder(&state),
    }
}

fn devices() -> Result<(), Error> {
    let state = state_folder().map_err(Error::Disk)?;
    let login = Login::read(&state).map_err(Error::Disk)?;
    let mut text = String::new();
    for SignedIn { device, name, age } in login.server()?.signed_in()? {
        let here = if device == login.number {
            ", this computer"
        } else {
            ""
        };
        let used = when(age);
        text += &format!("{device}: {name:?}, last used {used}{here}\n");
    }
    let written = io::stdout().write_all(text.as_bytes());
    written.map_err(Error::Disk)
}

fn sign_out(is_offline: bool) -> Result<(), Error> {
    let state = state_folder().map_err(Error::Disk)?;
    let path = state.join("login");
    // The server would not stop it.
    if is_offline && client::running(&state).map_err(Error::Disk)?.is_some() {
        let message = "`lagune sync` is still running. End it first";
        return Err(Error::Disk(io::Error::new(ErrorKind::WouldBlock, message)));
    }
    let login = match Login::read(&state) {
        // Nobody can do anything else with it.
        Err(error) if error.kind() == ErrorKind::InvalidData => {
            say(format!("{error}. {STILL_LISTED}"));
            let rest = fs::read(&path).map_err(Error::Disk)?;
            let rest = String::from_utf8_lossy(&rest);
            for token in rest.lines().filter_map(Token::parse) {
                token.forget();
            }
            fs::remove_file(path).map_err(Error::Disk)?;
            return storage::sync_folder(&state).map_err(Error::Disk);
        }
        login => login.map_err(Error::Disk)?,
    };
    if is_offline {
        say(STILL_LISTED);
    } else {
        let server = login.server().map(Remote::impatient);
        match server.and_then(|server| server.revoke(login.number)) {
            // Somebody else did it before.
            Ok(()) | Err(Error::Refused(Refusal::Denied)) => {}
            // Nobody can bring back the token, for example on a new Mac with the files of the old one.
            Err(Error::Keychain(error)) if error.kind() == ErrorKind::NotFound => say(format!(
                "the token is not in the keychain any more. {STILL_LISTED}"
            )),
            Err(error) => return Err(error),
        }
    }
    fs::remove_file(path).map_err(Error::Disk)?;
    login.token.forget();
    storage::sync_folder(&state).map_err(Error::Disk)
}

/// Another device or browser, or all others.
fn sign_out_others(device: Option<i64>) -> Result<(), Error> {
    let state = state_folder().map_err(Error::Disk)?;
    let login = Login::read(&state).map_err(Error::Disk)?;
    if device == Some(login.number) {
        return sign_out(false);
    }
    let server = login.server()?.impatient();
    // Before the password, so that whatever is denied after this is about the password.
    let signed_in = server.signed_in()?;
    if let Some(device) = device
        && !signed_in.iter().any(|it| it.device == device)
    {
        let message = format!("there is no device {device}, see `lagune devices`");
        return Err(Error::Disk(io::Error::new(ErrorKind::NotFound, message)));
    }
    let password = read_line().map_err(Error::Disk)?;
    let explain = |error| if_denied(error, "the password is wrong");
    server.sign_out(&password, device).map_err(explain)
}

struct Login {
    url: String,
    number: i64,
    token: Token,
}

impl Login {
    fn read(state: &Path) -> io::Result<Self> {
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
        Ok(Self {
            url: url.into(),
            number: number.parse().map_err(|_| damaged())?,
            token: Token::parse(token).ok_or_else(damaged)?,
        })
    }

    /// Another login may be one to another account, where nothing of the old state is true.
    fn state(&self, folder: &Path) -> PathBuf {
        folder.join(format!("{}.sqlite", self.number))
    }

    fn server(&self) -> Result<Remote, Error> {
        Ok(Remote::new(&self.url, self.token.read()?.as_bytes()))
    }
}

/// Where the login and the state of the device are. Nobody else may look into it, because the token is
/// as good as the password.
fn state_folder() -> io::Result<PathBuf> {
    let set = env::var_os("XDG_STATE_HOME").map(PathBuf::from);
    let folder = set
        .filter(|path| path.is_absolute())
        .or_else(|| Some(env::home_dir()?.join(".local/state")))
        .ok_or_else(|| io::Error::new(ErrorKind::NotFound, "this user has no home folder"))?;
    // The name before. A computer that logged in then goes on with what is there.
    let earlier = folder.join("cloud");
    let folder = folder.join("lagune");
    if !folder.try_exists()? && earlier.join("login").try_exists()? {
        return Ok(earlier);
    }
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&folder)?;
    Ok(folder)
}
