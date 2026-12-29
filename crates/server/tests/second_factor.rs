//! The second factor, as a browser, a program and whoever runs the server use it.

#[allow(dead_code, reason = "this needs only some of it")]
mod common;

use std::{
    fs::{self, File},
    path::Path,
    process::Command,
    sync::Barrier,
    thread,
    time::SystemTime,
};

use client::{Error, Remote};
use common::{PASSWORD, Process, create_account, empty_folder};
use hmac::{Hmac, KeyInit, Mac};
use protocol::{Cursor, Refusal};
use rusqlite::Connection;
use serde_json::{Value, json};
use sha1::Sha1;
use ureq::Agent;

/// What the app on a phone knows.
struct Phone(Vec<u8>);

impl Phone {
    /// With the key as the page shows it, in base32.
    fn new(key: &str) -> Self {
        let letters = "ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
        let bits: String = key
            .chars()
            .map(|letter| format!("{:05b}", letters.find(letter).unwrap()))
            .collect();
        let bytes = (0..bits.len() / 8).map(|at| &bits[8 * at..8 * at + 8]);
        let bytes = bytes.map(|byte| u8::from_str_radix(byte, 2).unwrap());
        Self(bytes.collect())
    }

    fn code(&self, step: u64) -> String {
        let mut mac = Hmac::<Sha1>::new_from_slice(&self.0).unwrap();
        mac.update(&step.to_be_bytes());
        let hash = mac.finalize().into_bytes();
        let at = usize::from(hash[19] & 15);
        let number = u32::from_be_bytes(hash[at..at + 4].try_into().unwrap());
        format!("{:06}", (number & 0x7fff_ffff) % 1_000_000)
    }
}

/// Each code is good for at least 30 seconds more, and so is the next one.
fn step() -> u64 {
    let time = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH);
    time.unwrap().as_secs() / 30
}

/// A browser of the account `ada`.
struct Browser<'a> {
    process: &'a Process,
    cookie: String,
}

impl<'a> Browser<'a> {
    /// The code that it needs, if any, is `code`.
    fn new(process: &'a Process, code: Option<&str>) -> Self {
        let mut answer = send(process, "login", &[], &login(PASSWORD, code));
        let text = answer.body_mut().read_to_string();
        assert_eq!(answer.status(), 200, "{text:?}");
        let cookie = answer.headers()["set-cookie"].to_str().unwrap();
        let cookie = cookie.split(';').next().unwrap().into();
        Self { process, cookie }
    }

    fn post(&self, path: &str, body: &Value) -> (u16, Value) {
        let headers = [("cookie", &*self.cookie), ("lagune-account", "ada")];
        read(send(self.process, path, &headers, body))
    }

    /// Turns the second factor on with the code of `step`. Returns the codes for an emergency too.
    fn turn_on(&self, step: u64) -> (Phone, Vec<String>) {
        let (status, offer) = self.post("second-factor", &json!({ "password": PASSWORD }));
        assert_eq!(status, 200);
        let key = offer["key"].as_str().unwrap();
        let phone = Phone::new(key);
        let on = json!({ "password": PASSWORD, "key": key, "code": phone.code(step) });
        let (status, answer) = self.post("second-factor/on", &on);
        assert_eq!(status, 200, "{answer}");
        (phone, codes(&answer))
    }
}

fn codes(answer: &Value) -> Vec<String> {
    serde_json::from_value(answer["codes"].clone()).unwrap()
}

type Answer = ureq::http::Response<ureq::Body>;

fn send(process: &Process, path: &str, headers: &[(&str, &str)], body: &Value) -> Answer {
    let agent: Agent = Agent::config_builder()
        .http_status_as_error(false)
        .build()
        .into();
    let mut request = agent
        .post(format!("{}/web/{path}", process.url()))
        .header("sec-fetch-site", "same-origin")
        .header("content-type", "application/json");
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    request.send(body.to_string()).unwrap()
}

fn read(mut answer: Answer) -> (u16, Value) {
    let text = answer.body_mut().read_to_string().unwrap();
    let body = serde_json::from_str(&text).unwrap_or_default();
    (answer.status().into(), body)
}

fn login(password: &str, code: Option<&str>) -> Value {
    json!({ "name": "ada", "password": password, "code": code, "device": "browser" })
}

fn sign_in(process: &Process, password: &str, code: Option<&str>) -> (u16, Value) {
    read(send(process, "login", &[], &login(password, code)))
}

fn refused(status: u16, error: &str) -> (u16, Value) {
    (status, json!({ "error": error }))
}

/// How many of several that use `code` at the same moment get in.
fn at_once(process: &Process, code: &str) -> usize {
    let barrier = Barrier::new(4);
    let try_it = || {
        barrier.wait();
        sign_in(process, PASSWORD, Some(code)).0
    };
    thread::scope(|scope| {
        let tries = [(); 4].map(|()| scope.spawn(try_it));
        let tries = tries.map(|it| it.join().unwrap());
        assert!(tries.iter().all(|it| [200, 403].contains(it)), "{tries:?}");
        tries.iter().filter(|it| **it == 200).count()
    })
}

#[test]
fn a_code_counts_once() {
    let folder = empty_folder("codes-once");
    create_account(&folder, "ada");
    let process = Process::start(&folder);
    let browser = Browser::new(&process, None);
    let (needed, wrong) = (refused(422, "code_needed"), refused(403, "code"));

    // Nothing counts before a code was right.
    let (_, offer) = browser.post("second-factor", &json!({ "password": PASSWORD }));
    let on = json!({ "password": PASSWORD, "key": offer["key"], "code": "no code" });
    assert_eq!(browser.post("second-factor/on", &on), wrong);
    assert_eq!(sign_in(&process, PASSWORD, None).0, 200);

    let step = step();
    let (phone, codes) = browser.turn_on(step);
    assert_eq!(codes.len(), 10);
    assert_eq!(sign_in(&process, PASSWORD, None), needed);
    assert_eq!(sign_in(&process, PASSWORD, Some(" ")), needed);
    // It was used to turn it on.
    assert_eq!(sign_in(&process, PASSWORD, Some(&phone.code(step))), wrong);
    let next = phone.code(step + 1);
    assert_eq!(at_once(&process, &next), 1);
    assert_eq!(at_once(&process, &codes[0]), 1);

    drop(process);
    let process = Process::start(&folder);
    assert_eq!(sign_in(&process, PASSWORD, Some(&next)), wrong);
    assert_eq!(sign_in(&process, PASSWORD, Some(&codes[0])), wrong);
    // As somebody may type it.
    let typed = codes[1].replace('-', " ").to_lowercase();
    let browser = Browser::new(&process, Some(&typed));
    let left = browser.post("second-factor", &json!({ "password": PASSWORD }));
    assert_eq!(left, (200, json!({ "codes": 8 })));
}

/// Whoever has taken the cookie, or even the password with it.
#[test]
fn a_thief_locks_nobody_out() {
    let folder = empty_folder("codes-thief");
    create_account(&folder, "ada");
    let process = Process::start(&folder);
    let browser = Browser::new(&process, None);
    let (_, codes_before) = browser.turn_on(step());

    // Without the password nobody learns that there is a second factor, not even with a right code.
    let code = &codes_before[0];
    assert_eq!(sign_in(&process, "wrong", None).0, 401);
    assert_eq!(sign_in(&process, "wrong", Some(code)).0, 401);
    let wrong = refused(403, "password");
    for path in [
        "second-factor",
        "second-factor/on",
        "second-factor/codes",
        "second-factor/off",
        "password",
    ] {
        let mut body = json!({ "password": "wrong", "old": "wrong", "key": "", "code": code });
        body["new"] = "another long password".into();
        assert_eq!(browser.post(path, &body), wrong, "{path}");
        if path == "second-factor" {
            continue;
        }
        body["password"] = PASSWORD.into();
        body["old"] = PASSWORD.into();
        body["code"] = "123".into();
        let expected = match path {
            "second-factor/on" => refused(409, "changed"),
            _ => refused(403, "code"),
        };
        assert_eq!(browser.post(path, &body), expected, "{path}");
    }
    // Nothing of that has used it, and nothing was changed.
    let body = json!({ "password": PASSWORD, "code": code });
    let (status, answer) = browser.post("second-factor/codes", &body);
    assert_eq!(status, 200);
    let new = codes(&answer);
    assert_eq!(new.len(), 10);
    let wrong = refused(403, "code");
    assert_eq!(sign_in(&process, PASSWORD, Some(&codes_before[1])), wrong);

    // Its owner needs no phone to sign out a thief, who would need a code to come back.
    let owner = Browser::new(&process, Some(&new[0]));
    let others = json!({ "password": PASSWORD, "others": true });
    assert_eq!(owner.post("browsers/out", &others).0, 200);
    assert_eq!(browser.post("second-factor", &body).0, 401);

    let body = json!({ "old": PASSWORD, "code": new[1], "new": "another long password" });
    assert_eq!(owner.post("password", &body).0, 200);
    let body = json!({ "password": "another long password", "code": new[2] });
    assert_eq!(owner.post("second-factor/off", &body).0, 200);
    assert_eq!(sign_in(&process, "another long password", None).0, 200);
}

#[test]
fn a_program_needs_a_code_too() {
    let folder = empty_folder("codes-program");
    create_account(&folder, "ada");
    let process = Process::start(&folder);
    let url = process.url();
    let (_, token) = client::login(&url, "ada", PASSWORD, "laptop").unwrap();
    let laptop = Remote::new(&url, &token);
    let step = step();
    let (phone, codes) = Browser::new(&process, None).turn_on(step);

    // What the programs of 0.1.0 and 0.1.1 send. All they show is the number of the status.
    let agent: Agent = Agent::config_builder()
        .http_status_as_error(false)
        .build()
        .into();
    let old = |password| {
        let body = protocol::encode(&("ada", password, "old"));
        let mut answer = agent.post(format!("{url}/login")).send(body).unwrap();
        let body = answer.body_mut().read_to_vec().unwrap();
        (answer.status().as_u16(), body)
    };
    let denied = protocol::encode(&Err::<(), _>(Refusal::Denied));
    assert_eq!(old(PASSWORD), (426, Vec::new()));
    assert_eq!(old("wrong"), (200, denied));

    let sign_in = |password, code| client::login_with_code(&url, "ada", password, "new", code);
    let asked = client::login(&url, "ada", PASSWORD, "new");
    assert!(matches!(asked, Err(Error::CodeNeeded)), "{asked:?}");
    let refused = sign_in("wrong", &codes[0]);
    assert!(matches!(refused, Err(Error::Refused(Refusal::Denied))));
    let [used, next] = [step, step + 1].map(|step| phone.code(step));
    let refused = sign_in(PASSWORD, &used);
    assert!(matches!(refused, Err(Error::Refused(Refusal::WrongCode))));
    sign_in(PASSWORD, &next).unwrap();
    sign_in(PASSWORD, &codes[0]).unwrap();

    // The one that was signed in before goes on.
    laptop.sync(1, Cursor::START, &Vec::new()).unwrap();
    assert_eq!(laptop.devices().unwrap().len(), 4);
}

#[test]
fn whoever_runs_the_server_can_turn_it_off() {
    let folder = empty_folder("codes-reset");
    create_account(&folder, "ada");
    let process = Process::start(&folder);
    let browser = Browser::new(&process, None);
    browser.turn_on(step());
    assert_eq!(sign_in(&process, PASSWORD, None).0, 422);
    let turn_off = |name| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_lagune-server"));
        let command = command.arg("second-factor-off").arg(&folder).arg(name);
        let output = command.output().unwrap();
        let said = String::from_utf8(output.stderr).unwrap();
        (output.status.success(), said)
    };
    let nobody = String::from("there is no account \"bob\"\n");
    assert_eq!(turn_off("bob"), (false, nobody));
    assert_eq!(turn_off("ada"), (true, String::new()));
    assert_eq!(sign_in(&process, PASSWORD, None).0, 200);
    // It can be turned on again, with another key.
    browser.turn_on(step());
}

/// Also those with a wrong code, or whoever knows the password could try them all.
#[test]
fn wrong_codes_are_tries_and_in_the_log() {
    let folder = empty_folder("codes-tries");
    let log = folder.with_extension("txt");
    let mut command = Command::new(env!("CARGO_BIN_EXE_lagune-server"));
    command.arg("start").arg(&folder).arg("127.0.0.1:0");
    command.env("LAGUNE_ACCOUNT", "ada");
    command.env("LAGUNE_PASSWORD", PASSWORD);
    command.stderr(File::create(&log).unwrap());
    let process = Process::spawn(command);
    let (_, codes) = Browser::new(&process, None).turn_on(step());
    let from = |address, code| {
        let headers = [("x-forwarded-for", address)];
        let answer = send(&process, "login", &headers, &login(PASSWORD, code));
        answer.status().as_u16()
    };
    assert_eq!(from("203.0.113.7", None), 422);
    for _ in 0..9 {
        assert_eq!(from("203.0.113.7", Some("wrong")), 403);
    }
    assert_eq!(from("203.0.113.7", Some(&codes[0])), 429);
    assert_eq!(from("203.0.113.8", Some(&codes[0])), 200);

    let said = fs::read_to_string(&log).unwrap();
    let wrong = r#"right password, wrong code: "ada" from 203.0.113.7 with "browser""#;
    let mut expected = vec![
        r#"signed in: "ada" with "browser""#,
        r#"right password, still without a code: "ada" from 203.0.113.7 with "browser""#,
    ];
    expected.extend([wrong; 9]);
    expected.push(r#"signed in: "ada" from 203.0.113.8 with "browser""#);
    assert!(said.lines().eq(expected), "{said}");
}

/// What is in the folder of an account stays as it was, so this is about the list of them.
#[test]
fn a_folder_from_before_there_were_codes_gets_them() {
    let of_0_1_1 = "DROP TABLE second_factors; DROP TABLE emergency_codes;";
    let of_0_1_0 = "DROP TRIGGER sign_out; DROP TABLE signed_out;
        ALTER TABLE devices DROP COLUMN began;";
    for (name, change) in [
        ("codes-0.1.1", of_0_1_1.to_owned()),
        ("codes-0.1.0", format!("{of_0_1_1} {of_0_1_0}")),
    ] {
        let folder = empty_folder(name);
        create_account(&folder, "ada");
        let process = Process::start(&folder);
        let (_, token) = client::login(&process.url(), "ada", PASSWORD, "laptop").unwrap();
        let Browser { cookie, .. } = Browser::new(&process, None);
        drop(process);
        execute(&folder, &change);

        let process = Process::start(&folder);
        let laptop = Remote::new(&process.url(), &token);
        laptop.sync(1, Cursor::START, &Vec::new()).unwrap();
        assert_eq!(sign_in(&process, PASSWORD, None).0, 200);
        let process = &process;
        let (_, codes) = Browser { process, cookie }.turn_on(step());
        assert_eq!(sign_in(process, PASSWORD, None).0, 422);
        assert_eq!(sign_in(process, PASSWORD, Some(&codes[0])).0, 200);
    }
}

fn execute(folder: &Path, change: &str) {
    let database = Connection::open(folder.join("accounts.sqlite")).unwrap();
    database.execute_batch(change).unwrap();
}
