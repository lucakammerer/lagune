//! `start`, which makes its first account itself, as in the image.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io::{Read, Write},
    net::TcpStream,
    path::Path,
    process::{Command, Output, Stdio},
};

use protocol::{Cursor, Refusal};
use server::{Accounts, Error};

use common::{Process, empty_folder};

#[allow(dead_code, reason = "this needs only some of it")]
mod common;

const PASSWORD: &str = "12 letters..";

fn server(args: [&str; 2], folder: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_lagune-server"));
    command.arg(args[0]).arg(folder).arg(args[1]);
    command
}

fn start(folder: &Path, password: &str) -> Command {
    let mut command = server(["start", "127.0.0.1:0"], folder);
    command.env("LAGUNE_ACCOUNT", "ada");
    command.env("LAGUNE_PASSWORD", password);
    command
}

/// What it says when it refuses.
fn refusal(output: &Output) -> &str {
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(output.stdout, b"");
    str::from_utf8(&output.stderr).unwrap()
}

fn is_denied<T>(result: Result<T, Error>) -> bool {
    matches!(result, Err(Error::Refused(Refusal::Denied)))
}

#[test]
fn the_first_start_makes_an_account() {
    let folder = empty_folder("start");
    // As if the server had been killed during its first start.
    let unfinished = folder.join(".lagune-unfinished");
    fs::create_dir(&unfinished).unwrap();
    fs::write(unfinished.join("accounts.sqlite"), "half").unwrap();
    drop(Process::spawn(start(&folder, PASSWORD)));
    assert!(!unfinished.exists());

    let sign_in = |password| {
        let accounts = Accounts::open(&folder.join("lagune")).unwrap();
        let token = accounts.login("ada", password, "test")?;
        Ok::<_, Error>(accounts.enter(&token)?.1)
    };
    assert!(sign_in(PASSWORD).unwrap().versions("a").unwrap().is_empty());

    // Another password later does not count, and none is needed any more.
    drop(Process::spawn(start(&folder, "another long password")));
    assert!(is_denied(sign_in("another long password")));
    let mut without = server(["start", "127.0.0.1:0"], &folder);
    without.env_remove("LAGUNE_ACCOUNT");
    without.env_remove("LAGUNE_PASSWORD");
    // The days after which earlier versions may go.
    without.arg("30");
    drop(Process::spawn(without));
    sign_in(PASSWORD).unwrap();
}

#[test]
fn without_a_name_and_a_good_password_it_does_not_start() {
    let folder = empty_folder("no-password");
    let mut missing = start(&folder, "");
    missing.env_remove("LAGUNE_PASSWORD");
    // In characters, not in bytes.
    for mut command in [missing, start(&folder, ""), start(&folder, "elf ä ö ü ß")] {
        assert_eq!(
            refusal(&command.output().unwrap()),
            "LAGUNE_PASSWORD is missing or has less than 12 characters\n"
        );
    }
    let mut nameless = start(&folder, PASSWORD);
    nameless.env_remove("LAGUNE_ACCOUNT");
    assert_eq!(
        refusal(&nameless.output().unwrap()),
        "LAGUNE_ACCOUNT is missing: the name of the account\n"
    );
    for (name, text) in [
        ("LAGUNE_KEEP_FREE_MB", "much"),
        ("LAGUNE_ADDRESS_HEADER", "not a header"),
    ] {
        let mut command = start(&folder, PASSWORD);
        let output = command.env(name, text).output().unwrap();
        assert_eq!(refusal(&output).lines().count(), 1, "{name}");
    }
    assert_eq!(fs::read_dir(&folder).unwrap().count(), 0);
}

/// A copy of the folder broke off, or somebody made it by hand. A server without an account would look
/// healthy, but nobody could sign in.
#[test]
fn a_folder_without_accounts_gets_one() {
    let folder = empty_folder("no-accounts");
    let accounts = folder.join("lagune");
    fs::create_dir(&accounts).unwrap();
    let mut without = start(&folder, PASSWORD);
    without.env_remove("LAGUNE_PASSWORD");
    assert_eq!(
        refusal(&without.output().unwrap()),
        "LAGUNE_PASSWORD is missing or has less than 12 characters\n"
    );
    let process = Process::spawn(start(&folder, PASSWORD));
    let (_, laptop) = client::login(&process.url(), "ada", PASSWORD, "laptop").unwrap();
    let laptop = client::Remote::new(&process.url(), &laptop);
    laptop.put(b"bytes").unwrap();
    drop(process);

    // If there are files, somebody misses them.
    for file in fs::read_dir(&accounts).unwrap() {
        let path = file.unwrap().path();
        if path.is_file() {
            fs::remove_file(path).unwrap();
        }
    }
    let refuses = || {
        let output = start(&folder, PASSWORD).output().unwrap();
        let message = refusal(&output);
        assert!(message.contains("accounts.sqlite"), "{message}");
        assert_eq!(message.lines().count(), 1);
    };
    refuses();
    // Also if the journal is missing too.
    let mut journals = 0;
    for account in fs::read_dir(&accounts).unwrap() {
        let account = account.unwrap().path();
        if !account.is_dir() {
            continue;
        }
        for file in fs::read_dir(account).unwrap() {
            let path = file.unwrap().path();
            if path.is_file() {
                journals += usize::from(path.ends_with("journal.sqlite"));
                fs::remove_file(path).unwrap();
            }
        }
    }
    assert_eq!(journals, 1);
    refuses();
}

/// It is there on every new disk, and nobody has put it there.
#[test]
fn a_new_disk_is_as_good_as_an_empty_folder() {
    let folder = empty_folder("new-disk");
    fs::create_dir(folder.join("lost+found")).unwrap();
    drop(Process::spawn(start(&folder, PASSWORD)));
    assert!(folder.join("lost+found").exists());
}

/// More than there is on any disk has to stay free.
#[test]
fn it_leaves_some_of_the_disk_free() {
    let folder = empty_folder("start-keep-free");
    let mut command = start(&folder, PASSWORD);
    command.env(common::KEEP_FREE, "1000000000000");
    let process = Process::spawn(command);
    let (_, laptop) = client::login(&process.url(), "ada", PASSWORD, "laptop").unwrap();
    let laptop = client::Remote::new(&process.url(), &laptop);
    let refused = laptop.put(b"bytes");
    assert!(
        matches!(refused, Err(client::Error::Refused(Refusal::Full))),
        "{refused:?}"
    );
}

/// For example a folder that was mounted by mistake.
#[test]
fn files_of_others_stay_alone() {
    let folder = empty_folder("foreign");
    fs::write(folder.join("letter.txt"), "mine").unwrap();
    let output = start(&folder, PASSWORD).output().unwrap();
    let message = refusal(&output);
    assert!(message.contains("letter.txt"), "{message}");
    assert_eq!(message.lines().count(), 1);
    assert_eq!(fs::read_dir(&folder).unwrap().count(), 1);
}

/// A volume from before the program was called Lagune, with the variables of that time.
#[test]
fn the_earlier_names_still_count() {
    let folder = empty_folder("earlier-names");
    let earlier = |password: &str| {
        let mut command = start(&folder, "");
        for name in ["LAGUNE_ACCOUNT", "LAGUNE_PASSWORD"] {
            command.env_remove(name);
        }
        command.env("CLOUD_ACCOUNT", "ada");
        command.env("CLOUD_PASSWORD", password);
        command
    };
    // What it left there.
    fs::write(folder.join(".demo-lock"), "").unwrap();
    drop(Process::spawn(earlier(PASSWORD)));
    let [now, before] = ["lagune", "cloud"].map(|name| folder.join(name));
    fs::rename(&now, &before).unwrap();
    drop(Process::spawn(earlier(PASSWORD)));
    assert!(!now.exists());
    let accounts = Accounts::open(&before).unwrap();
    accounts.login("ada", PASSWORD, "test").unwrap();
    drop(accounts);

    // The new ones come first.
    let mut both = earlier("too short");
    both.env("LAGUNE_ACCOUNT", "ada");
    both.env("LAGUNE_PASSWORD", PASSWORD);
    drop(Process::spawn(both));
    assert!(!now.exists());

    let new = "another long password";
    assert_eq!(set_password(&folder, "ada", new, false).1, "");
    let accounts = Accounts::open(&before).unwrap();
    accounts
        .login("ada", "another long password", "test")
        .unwrap();
}

/// Whether it worked, and what it said.
fn set_password(folder: &Path, name: &str, password: &str, with_devices: bool) -> (bool, String) {
    let mut command = server(["password", name], folder);
    command.args(with_devices.then_some("all"));
    say(command, password)
}

fn say(mut command: Command, password: &str) -> (bool, String) {
    command.stdin(Stdio::piped()).stderr(Stdio::piped());
    let mut process = command.spawn().unwrap();
    // It may have refused already.
    let _ = writeln!(process.stdin.take().unwrap(), "{password}");
    let output = process.wait_with_output().unwrap();
    let message = String::from_utf8(output.stderr).unwrap();
    (output.status.success(), message)
}

/// Whoever runs the server can set a new one while it runs.
#[test]
fn a_forgotten_password_is_replaced() {
    let folder = empty_folder("forgotten");
    let process = Process::spawn(start(&folder, PASSWORD));
    let (_, laptop) = client::login(&process.url(), "ada", PASSWORD, "laptop").unwrap();
    let sign_in = |password: &str| client::login(&process.url(), "ada", password, "test").is_ok();

    for (name, password, says) in [
        ("ada", "11 letters.", "12"),
        ("ada", "", "12"),
        ("bob", "another long password", "bob"),
    ] {
        let (is_set, message) = set_password(&folder, name, password, true);
        assert!(!is_set && message.contains(says), "{message}");
        assert_eq!(message.lines().count(), 1);
    }
    let nothing = empty_folder("forgotten-nothing");
    assert!(!set_password(&nothing, "ada", PASSWORD, false).0);
    assert!(sign_in(PASSWORD));

    let [first, second] = ["another long password", "and one more of them"];
    // The folder of `start`, or the one with the accounts in it.
    let done = (true, String::new());
    assert_eq!(set_password(&folder, "ada", first, false), done);
    assert!(!sign_in(PASSWORD) && sign_in(first));
    let accounts = folder.join("lagune");
    assert_eq!(set_password(&accounts, "ada", second, false), done);
    assert!(!sign_in(first) && sign_in(second));
    // Computers that sync stay signed in, unless somebody wants all of them out.
    let laptop = client::Remote::new(&process.url(), &laptop);
    assert_eq!(laptop.devices().unwrap().len(), 4);
    assert_eq!(set_password(&folder, "ada", first, true), done);
    let denied = laptop.sync(1, Cursor::START, &Vec::new());
    assert!(matches!(
        denied,
        Err(client::Error::Refused(Refusal::Denied))
    ));
}

#[test]
fn an_account_more_needs_a_good_password_too() {
    let folder = empty_folder("create");
    let create = |password| say(server(["create", "ada"], &folder), password);
    let (is_made, message) = create("11 letters.");
    assert!(!is_made && message.contains("12"), "{message}");
    assert_eq!(create(PASSWORD), (true, String::new()));
}

/// Whoever runs the server can see there that somebody guesses, or was right.
#[test]
fn the_log_says_who_signs_in_and_no_password() {
    let folder = empty_folder("log");
    let log = folder.with_extension("txt");
    let mut command = start(&folder, PASSWORD);
    command.stderr(File::create(&log).unwrap());
    let process = Process::spawn(command);
    let sign_in = |name: &str, password: &str, device: &str, from: &str| {
        let body = protocol::encode(&(name, password, device));
        let mut stream = TcpStream::connect(&process.address).unwrap();
        let head = format!(
            "POST /login HTTP/1.1\r\nhost: x\r\nx-forwarded-for: {from}\r\n\
             connection: close\r\ncontent-length: {}\r\n\r\n",
            body.len()
        );
        stream.write_all(head.as_bytes()).unwrap();
        stream.write_all(&body).unwrap();
        stream.read_to_end(&mut Vec::new()).unwrap();
    };
    sign_in("ada", PASSWORD, "a\nb\u{1b}[2J", "203.0.113.7");
    sign_in("ada", "a wrong password", "laptop", "203.0.113.8");
    // Somebody has typed it into the wrong field.
    sign_in("my password", "ada", &"x".repeat(1000), "203.0.113.9");
    let said = fs::read_to_string(&log).unwrap();
    let long = "x".repeat(50);
    let expected = [
        r#"signed in: "ada" from 203.0.113.7 with "a\nb\u{1b}[2J""#,
        r#"wrong password: "ada" from 203.0.113.8 with "laptop""#,
        &format!("no such account from 203.0.113.9 with {long:?}"),
    ];
    assert!(said.lines().eq(expected), "{said}");
}

/// Everybody can reach the demo, so nothing of an account may be near it.
#[test]
fn the_website_leaves_accounts_alone() {
    fn all(folder: &Path, files: &mut BTreeSet<(String, Vec<u8>)>) {
        for entry in fs::read_dir(folder).unwrap() {
            let path = entry.unwrap().path();
            let name = path.display().to_string();
            if path.is_dir() {
                all(&path, files);
                files.insert((name, Vec::new()));
            } else {
                files.insert((name, fs::read(&path).unwrap()));
            }
        }
    }
    let folder = empty_folder("site-of-accounts");
    drop(Process::spawn(start(&folder, PASSWORD)));
    let look = || {
        let mut files = BTreeSet::new();
        all(&folder, &mut files);
        files
    };
    let before = look();
    for folder in [&folder, &folder.join("lagune")] {
        let output = server(["site", "127.0.0.1:0"], folder).output().unwrap();
        assert_eq!(refusal(&output).lines().count(), 1);
    }
    assert!(look() == before);
}

/// The status of an answer to nothing, because a try counts before anybody reads the body.
fn ask(address: &str, headers: &str) -> String {
    let mut stream = TcpStream::connect(address).unwrap();
    write!(
        stream,
        "POST /login HTTP/1.1\r\nhost: x\r\nconnection: close\r\n{headers}\r\n\
         content-length: 0\r\n\r\n"
    )
    .unwrap();
    let mut answer = String::new();
    stream.read_to_string(&mut answer).unwrap();
    answer[9..12].to_owned()
}

#[test]
fn an_address_may_try_ten_times_to_sign_in() {
    let folder = empty_folder("sign-ins");
    let process = Process::spawn(start(&folder, PASSWORD));
    let ask_from = |address: &str, from: &str| ask(address, &format!("x-forwarded-for: {from}"));
    for number in 0..10 {
        let from = format!("198.51.100.{number}, 203.0.113.7");
        assert_eq!(ask_from(&process.address, &from), "400");
    }
    assert_eq!(
        ask_from(&process.address, "198.51.100.99, 203.0.113.7"),
        "429"
    );
    assert_eq!(ask_from(&process.address, "203.0.113.8"), "400");
    drop(process);

    // Without a proxy that says who asks, nothing is counted.
    let process = Process::start(&folder.join("lagune"));
    for _ in 0..12 {
        assert_eq!(ask_from(&process.address, "203.0.113.7"), "400");
    }
}

/// Some companies give so many networks to everybody who asks.
#[test]
fn the_networks_of_one_line_may_try_forty_times_together() {
    let folder = empty_folder("sign-ins-of-a-line");
    let process = Process::spawn(start(&folder, PASSWORD));
    let ask_from = |from: &str| ask(&process.address, &format!("x-forwarded-for: {from}"));
    let answers = (0..1000).map(|number| ask_from(&format!("2001:db8:1:{number:x}::1")));
    assert_eq!(answers.filter(|status| status == "400").count(), 40);
    assert_eq!(ask_from("2001:db8:2::1"), "400");
    assert_eq!(ask_from("203.0.113.7"), "400");
}

/// Whoever is told to come back later has not used up a try, but does not get another one for it either.
#[test]
fn a_try_counts_if_somebody_looks_at_the_password() {
    let folder = empty_folder("sign-ins-in-line");
    let process = Process::spawn(start(&folder, PASSWORD));
    let body = protocol::encode(&("ada", "wrong", "stranger"));
    // All tries of ten addresses at once are more than can wait.
    let tries = (0..100).map(|number| {
        let from = format!("203.0.113.{}", number % 10);
        let head = format!(
            "POST /login HTTP/1.1\r\nhost: x\r\nconnection: close\r\nx-forwarded-for: {from}\r\n\
             content-length: {}\r\n\r\n",
            body.len()
        );
        let mut stream = TcpStream::connect(&process.address).unwrap();
        let request = [head.as_bytes(), &body].concat();
        stream.write_all(&request).unwrap();
        (from, stream)
    });
    let tries: Vec<_> = tries.collect();
    let mut left = BTreeMap::new();
    for (from, mut stream) in tries {
        let mut answer = Vec::new();
        stream.read_to_end(&mut answer).unwrap();
        let is_busy = answer.starts_with(b"HTTP/1.1 503");
        assert!(is_busy || answer.starts_with(b"HTTP/1.1 200"));
        *left.entry(from).or_insert(0) += usize::from(is_busy);
    }
    assert!(left.values().any(|left| *left > 0));
    for (from, left) in left {
        let from = format!("x-forwarded-for: {from}");
        let answers = (0..20).map(|_| ask(&process.address, &from));
        let tries = answers.filter(|status| status == "400").count();
        assert_eq!(tries, left, "{from}");
    }
}

/// With two proxies, the last entry is the address of the first one.
#[test]
fn another_header_can_say_who_asks() {
    let folder = empty_folder("two-proxies");
    let mut command = start(&folder, PASSWORD);
    command.env("LAGUNE_ADDRESS_HEADER", "CF-Connecting-IP");
    let process = Process::spawn(command);
    let ask_from = |visitor: &str, proxy: usize| {
        let headers = format!("cf-connecting-ip: {visitor}\r\nx-forwarded-for: 198.51.100.{proxy}");
        ask(&process.address, &headers)
    };
    for number in 0..10 {
        assert_eq!(ask_from("203.0.113.7", number), "400");
    }
    assert_eq!(ask_from("203.0.113.7", 99), "429");
    assert_eq!(ask_from("203.0.113.8", 1), "400");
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
        command.output().unwrap().status.success()
    };
    assert!(is_healthy());
    drop(process);
    assert!(!is_healthy());
}
