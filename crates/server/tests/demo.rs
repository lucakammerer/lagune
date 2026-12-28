//! The server with made-up files, as in the image.

use std::{
    fs,
    io::{Read, Write},
    net::TcpStream,
    path::{Path, PathBuf},
    process::{Command, Output},
};

use protocol::Refusal;
use server::{Accounts, Error};

use common::{Process, empty_folder};

#[allow(dead_code, reason = "this needs only some of it")]
mod common;

const PASSWORD: &str = "sixteen letters.";

fn files() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../demo")
}

fn demo(folder: &Path, password: &str) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_lagune-server"));
    command.arg("demo").args([folder, "127.0.0.1:0".as_ref()]);
    command.arg(files()).env("LAGUNE_ACCOUNT", "demo");
    command.env("LAGUNE_PASSWORD", password);
    command
}

fn run(mut command: Command) -> Output {
    command.output().unwrap()
}

#[test]
fn the_first_start_makes_an_account_with_a_history() {
    let folder = empty_folder("demo");
    // As if the server had been killed during its first start.
    let unfinished = folder.join(".demo-unfinished");
    fs::create_dir(&unfinished).unwrap();
    fs::write(unfinished.join("accounts.sqlite"), "half").unwrap();
    drop(Process::spawn(demo(&folder, PASSWORD)));

    let look = |password| {
        let accounts = Accounts::open(&folder.join("lagune")).unwrap();
        let token = accounts.login("demo", password, "test")?;
        Ok::<_, Error>((accounts.enter(&token)?.1, accounts.devices(&token)?))
    };
    let (server, devices) = look(PASSWORD).unwrap();
    let list = server.versions("Reisen/Lissabon 2027/Packliste.txt");
    let list = list.unwrap();
    let of = |name| devices.iter().find(|(_, it)| it == name).unwrap().0;
    let from: Vec<_> = list.iter().map(|version| version.device).collect();
    let expected = ["Arbeitsrechner", "Zweitrechner", "Laptop"].map(of);
    assert_eq!(from, expected);
    assert!(list[0].is_current);
    let hours: Vec<_> = list.iter().map(|it| it.age.unwrap() / 3600).collect();
    assert!(hours[0] >= 24 && hours[0] < 48, "{hours:?}");
    assert!(hours.windows(2).all(|it| it[1] > it[0] + 12), "{hours:?}");
    let copy = server.versions("Rezepte/Linsensuppe (conflict).md");
    let from: Vec<_> = copy.unwrap().iter().map(|it| it.device).collect();
    assert_eq!(from, [of("Arbeitsrechner")]);
    let deleted = server.deleted().unwrap();
    let paths: Vec<_> = deleted.iter().map(|it| &*it.path).collect();
    let expected = ["Reisen/Lissabon 2027/Alte Route.txt", "Notizen/Einkauf.txt"];
    assert_eq!(paths, expected);
    server
        .restore(of("Laptop"), paths[1], deleted[1].version)
        .unwrap();
    drop(server);

    // Another password later does not count, and what was changed meanwhile stays.
    drop(Process::spawn(demo(&folder, "another long password")));
    let denied = look("another long password").map(|_| ());
    assert!(matches!(denied, Err(Error::Refused(Refusal::Denied))));
    let (server, _) = look(PASSWORD).unwrap();
    assert_eq!(server.deleted().unwrap().len(), 1);
}

#[test]
fn without_a_good_password_it_does_not_start() {
    let folder = empty_folder("no-password");
    let short = "fifteen letters";
    let mut missing = demo(&folder, "");
    missing.env_remove("LAGUNE_PASSWORD");
    for command in [missing, demo(&folder, ""), demo(&folder, short)] {
        let output = run(command);
        assert!(!output.status.success());
        let message = String::from_utf8(output.stderr).unwrap();
        assert_eq!(
            message,
            "LAGUNE_PASSWORD is missing or has less than 16 characters\n"
        );
    }
    assert_eq!(fs::read_dir(&folder).unwrap().count(), 0);
}

/// A volume from before the program was called Lagune, with the variables of that time.
#[test]
fn the_earlier_names_still_count() {
    let folder = empty_folder("earlier-names");
    let earlier = |password: &str| {
        let mut command = demo(&folder, "");
        for name in ["LAGUNE_ACCOUNT", "LAGUNE_PASSWORD"] {
            command.env_remove(name);
        }
        command.env("CLOUD_ACCOUNT", "demo");
        command.env("CLOUD_PASSWORD", password);
        command
    };
    drop(Process::spawn(earlier(PASSWORD)));
    let [now, before] = ["lagune", "cloud"].map(|name| folder.join(name));
    fs::rename(&now, &before).unwrap();
    drop(Process::spawn(earlier(PASSWORD)));
    assert!(!now.exists());
    let accounts = Accounts::open(&before).unwrap();
    accounts.login("demo", PASSWORD, "test").unwrap();
    drop(accounts);

    // The new ones come first.
    let mut both = earlier("too short");
    both.env("LAGUNE_ACCOUNT", "demo");
    both.env("LAGUNE_PASSWORD", PASSWORD);
    drop(Process::spawn(both));
    assert!(!now.exists());
}

/// Nothing in the body, because a try counts before anybody reads that.
#[test]
fn an_address_may_try_ten_times_to_sign_in() {
    let folder = empty_folder("sign-ins");
    let process = Process::spawn(demo(&folder, PASSWORD));
    let ask = |address: &str, from: &str| {
        let mut stream = TcpStream::connect(address).unwrap();
        write!(
            stream,
            "POST /login HTTP/1.1\r\nhost: x\r\nconnection: close\r\nx-forwarded-for: {from}\r\n\
             content-length: 0\r\n\r\n"
        )
        .unwrap();
        let mut answer = String::new();
        stream.read_to_string(&mut answer).unwrap();
        answer[9..12].to_owned()
    };
    for number in 0..10 {
        let from = format!("198.51.100.{number}, 203.0.113.7");
        assert_eq!(ask(&process.address, &from), "400");
    }
    assert_eq!(ask(&process.address, "198.51.100.99, 203.0.113.7"), "429");
    assert_eq!(ask(&process.address, "203.0.113.8"), "400");
    drop(process);

    // Without a proxy that says who asks, nothing is counted.
    let process = Process::start(&folder.join("lagune"));
    for _ in 0..12 {
        assert_eq!(ask(&process.address, "203.0.113.7"), "400");
    }
}

/// Docker asks this about the container, and nobody gets there before the answer is good.
#[test]
fn the_health_check_tells_whether_the_server_answers() {
    let folder = empty_folder("health");
    let process = Process::start(&folder);
    let address = process.address.clone();
    let is_healthy = || {
        let mut command = Command::new(env!("CARGO_BIN_EXE_lagune-server"));
        command.args(["health", &address]);
        run(command).status.success()
    };
    assert!(is_healthy());
    drop(process);
    assert!(!is_healthy());
}
