//! The second factor of an account: codes from an app on a phone that change every 30 seconds, as in
//! RFC 6238, and some for an emergency.

use std::io;

use hmac::{Hmac, KeyInit, Mac};
use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};
use protocol::Refusal;
use qrcodegen::{QrCode, QrCodeEcc};
use rusqlite::{Connection, OptionalExtension};
use serde::Serialize;
use sha1::Sha1;

use crate::{Error, random, web::NAME};

/// How long a code counts, in seconds.
const STEP: i64 = 30;

/// As long as RFC 4226 recommends.
type Key = [u8; 20];

/// How many digits it has.
const DIGITS: usize = 6;

/// How many codes for an emergency there are.
const CODES: usize = 10;

/// After so many wrong codes in [`A_DAY`] only two in a row count. Each is right with three in a million,
/// so with one after the other from many addresses somebody would need only hours.
const GUESSES: u32 = 20;

const A_DAY: i64 = 24 * 60 * 60;

/// What everybody who knows the password sees before they change something.
#[derive(Serialize)]
#[serde(untagged)]
pub enum Factor {
    /// Nothing of this is stored. It counts when it comes back together with a code.
    Off {
        key: String,
        /// The QR code with the key: how many squares it is wide, and the dark ones as the path of an
        /// SVG.
        size: i32,
        path: String,
    },
    On {
        /// How many of those for an emergency are left.
        codes: u32,
        /// How many wrong ones there were with the right password in [`A_DAY`], and [`GUESSES`] at most.
        wrong: u32,
    },
}

/// `name` is that of the account, for whoever has several in the app.
pub fn look(database: &Connection, account: &str, name: &str, now: i64) -> Result<Factor, Error> {
    if is_on(database, account)? {
        let codes = database
            .prepare_cached("SELECT count(*) FROM emergency_codes WHERE account = ?1")?
            .query_row([account], |row| row.get(0))?;
        let wrong = wrong_codes(database, account, now)?;
        return Ok(Factor::On { codes, wrong });
    }
    let key = write(&random::<20>()?);
    // A longer one might not fit.
    let name: String = name.chars().take(64).collect();
    let name = utf8_percent_encode(&name, NON_ALPHANUMERIC);
    let address = format!("otpauth://totp/{NAME}:{name}?secret={key}&issuer={NAME}");
    let image = QrCode::encode_text(&address, QrCodeEcc::Medium).map_err(io::Error::other)?;
    let size = image.size();
    let dark = (0..size).flat_map(|y| (0..size).map(move |x| (x, y)));
    let dark = dark.filter(|&(x, y)| image.get_module(x, y));
    let path = dark.map(|(x, y)| format!("M{x} {y}h1v1h-1z")).collect();
    Ok(Factor::Off { key, size, path })
}

/// From here on the account needs a code. `code` shows that the app has the key and that the clocks are
/// right. Returns the codes for an emergency.
pub fn turn_on(
    change: &Connection,
    account: &str,
    key: &str,
    code: &str,
    now: i64,
) -> Result<Vec<String>, Error> {
    if is_on(change, account)? {
        return Err(Error::Changed);
    }
    let key = read(key).ok_or(Error::NotUnderstood)?;
    let step = step_of(&key, &plain(code), now, 0).ok_or(Refusal::WrongCode)?;
    change.execute(
        "INSERT INTO second_factors VALUES (?1, ?2, ?3)",
        (account, key, step),
    )?;
    make_codes(change, account)
}

/// Those from before are worth nothing then.
pub fn renew_codes(change: &Connection, account: &str) -> Result<Vec<String>, Error> {
    match is_on(change, account)? {
        true => make_codes(change, account),
        false => Err(Error::Changed),
    }
}

pub fn turn_off(change: &Connection, account: &str) -> Result<(), Error> {
    for table in ["emergency_codes", "second_factors"] {
        let deletion = format!("DELETE FROM {table} WHERE account = ?1");
        change.execute(&deletion, [account])?;
    }
    forget_wrong_codes(change, account)
}

/// For a new password, because whoever has guessed does not know that one.
pub fn forget_wrong_codes(change: &Connection, account: &str) -> Result<(), Error> {
    change.execute("DELETE FROM wrong_codes WHERE account = ?1", [account])?;
    Ok(())
}

fn wrong_codes(database: &Connection, account: &str, now: i64) -> Result<u32, Error> {
    let count = "SELECT count(*) FROM wrong_codes WHERE account = ?1 AND time > ?2";
    let mut count = database.prepare_cached(count)?;
    Ok(count.query_row((account, now - A_DAY), |row| row.get(0))?)
}

/// Fails if the account needs a code and `code` is not one. Nobody can use it again as soon as `change`
/// is written, so whatever it is for belongs in there too. But `change` has to be written also if this
/// fails, because a wrong one counts. Only for whoever knows the password, because it says whether there
/// is a second factor.
pub fn check(
    change: &Connection,
    account: &str,
    code: Option<&str>,
    now: i64,
) -> Result<(), Error> {
    let factor: Option<(Key, i64)> = change
        .prepare_cached("SELECT secret, latest FROM second_factors WHERE account = ?1")?
        .query_row([account], |row| Ok((row.get(0)?, row.get(1)?)))
        .optional()?;
    let Some((key, latest)) = factor else {
        return Ok(());
    };
    let code = plain(code.unwrap_or_default());
    if code.is_empty() {
        return Err(Error::CodeNeeded);
    }
    let is_guessed = wrong_codes(change, account, now)? >= GUESSES;
    // The answer is the same for the right one, or it would tell which one that is.
    if is_guessed && code.len() == DIGITS {
        return Err(Refusal::TwoCodes.into());
    }
    let used = match step_of(&key, &code, now, latest) {
        Some(step) => change.execute(
            "UPDATE second_factors SET latest = ?2 WHERE account = ?1",
            (account, step),
        )?,
        None => change.execute(
            "DELETE FROM emergency_codes WHERE account = ?1 AND code = ?2",
            (account, hash(&code)),
        )?,
    };
    if used == 1 {
        return Ok(());
    }
    // More of them change nothing, and would only fill the disk.
    if !is_guessed {
        let old = "DELETE FROM wrong_codes WHERE account = ?1 AND time <= ?2";
        change.execute(old, (account, now - A_DAY))?;
        change.execute("INSERT INTO wrong_codes VALUES (?1, ?2)", (account, now))?;
    }
    Err(Refusal::WrongCode.into())
}

fn is_on(database: &Connection, account: &str) -> Result<bool, Error> {
    let mut factor = database.prepare_cached("SELECT 1 FROM second_factors WHERE account = ?1")?;
    Ok(factor.exists([account])?)
}

fn make_codes(change: &Connection, account: &str) -> Result<Vec<String>, Error> {
    change.execute("DELETE FROM emergency_codes WHERE account = ?1", [account])?;
    let mut codes = Vec::new();
    for _ in 0..CODES {
        let code = write(&random::<10>()?);
        change.execute(
            "INSERT INTO emergency_codes VALUES (?1, ?2)",
            (account, hash(&code)),
        )?;
        let parts = [0, 4, 8, 12].map(|at| &code[at..at + 4]);
        codes.push(parts.join("-"));
    }
    Ok(codes)
}

/// They are random and long, so unlike a password they need no slow hash.
fn hash(code: &str) -> [u8; 32] {
    blake3::hash(code.as_bytes()).into()
}

/// However somebody has typed it.
fn plain(code: &str) -> String {
    let code = code.chars().filter(char::is_ascii_alphanumeric);
    code.collect::<String>().to_ascii_uppercase()
}

/// The step that `code` belongs to: this one, or the one before or after it, because no two clocks are
/// the same. Only one after `latest`, so that nobody can use a code that they saw somebody type. `code` can
/// also be two in a row. Then it is the step of the second one, and both are after `latest`.
fn step_of(key: &Key, code: &str, now: i64, latest: i64) -> Option<i64> {
    let is_pair = code.len() > DIGITS;
    let step = now / STEP;
    (step - 1..=step + 1).find(|&step| {
        let first = step - i64::from(is_pair);
        let codes = (first..=step).map(|step| code_of(key, step));
        first > latest && codes.collect::<String>() == code
    })
}

/// As in RFC 4226.
fn code_of(key: &Key, step: i64) -> String {
    // A key that is shorter than a block of the hash is filled up with zeros.
    let mut block = [0; 64];
    block[..key.len()].copy_from_slice(key);
    let mut mac = Hmac::<Sha1>::new(&block.into());
    mac.update(&step.to_be_bytes());
    let hash: [u8; 20] = mac.finalize().into_bytes().into();
    let at = usize::from(hash[19] & 15);
    let part = [hash[at] & 127, hash[at + 1], hash[at + 2], hash[at + 3]];
    format!("{:06}", u32::from_be_bytes(part) % 1_000_000)
}

/// Base32 as in RFC 4648, which every such app reads.
const LETTERS: &[u8; 32] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";

/// `bytes` are a multiple of five, so nothing has to be filled up.
fn write(bytes: &[u8]) -> String {
    let mut text = String::new();
    for part in bytes.chunks(5) {
        let bits = part
            .iter()
            .fold(0_u64, |bits, byte| bits << 8 | u64::from(*byte));
        let letters = (0..8).rev().map(|at| bits >> (5 * at) & 31);
        text.extend(letters.map(|letter| char::from(LETTERS[letter as usize])));
    }
    text
}

fn read(text: &str) -> Option<Key> {
    let mut key = Vec::new();
    for part in text.as_bytes().chunks(8) {
        let mut bits = 0_u64;
        for letter in part {
            let value = LETTERS.iter().position(|it| it == letter)?;
            bits = bits << 5 | value as u64;
        }
        key.extend_from_slice(&bits.to_be_bytes()[3..]);
    }
    // One that is not as long as ours has another length here, or is not the same when it is written.
    let key: Key = key.try_into().ok()?;
    (write(&key) == text).then_some(key)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// From the appendix of RFC 6238. There they have eight digits, and these are the last six.
    #[test]
    fn codes_are_those_of_the_rfc() {
        let key = b"12345678901234567890";
        assert_eq!(write(key), "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ");
        for (time, code) in [
            (59, "287082"),
            (1_111_111_109, "081804"),
            (1_111_111_111, "050471"),
            (1_234_567_890, "005924"),
            (2_000_000_000, "279037"),
            (20_000_000_000, "353130"),
        ] {
            assert_eq!(code_of(key, time / STEP), code);
        }
    }

    #[test]
    fn a_code_counts_one_step_before_and_after_it() {
        let key = random().unwrap();
        let (step, now) = (50_000_000, 50_000_000 * STEP);
        let code = code_of(&key, step);
        let at = |now, latest| step_of(&key, &code, now, latest);
        for (now, expected) in [
            (now - STEP - 1, None),
            (now - STEP, Some(step)),
            (now, Some(step)),
            (now + 2 * STEP - 1, Some(step)),
            (now + 2 * STEP, None),
        ] {
            assert_eq!(at(now, 0), expected, "{now}");
        }
        assert_eq!(at(now, step - 1), Some(step));
        assert_eq!(at(now, step), None);

        let [before, after] = [step - 1, step + 1].map(|step| code_of(&key, step));
        let pair = |code: &str, latest| step_of(&key, code, now, latest);
        assert_eq!(pair(&format!("{before}{code}"), step - 2), Some(step));
        assert_eq!(pair(&format!("{before}{code}"), step - 1), None);
        assert_eq!(pair(&format!("{code}{after}"), step - 1), Some(step + 1));
        for wrong in [format!("{after}{code}"), format!("{before}{after}")] {
            assert_eq!(pair(&wrong, 0), None);
        }
    }

    #[test]
    fn only_a_key_of_ours_is_read() {
        let key: Key = random().unwrap();
        let text = write(&key);
        assert_eq!(read(&text), Some(key));
        for wrong in [
            "",
            &text[1..],
            &text[8..],
            &format!("{text}AAAAAAAA"),
            &text.to_lowercase(),
            &text.replace(&text[..1], "1"),
        ] {
            assert_eq!(read(wrong), None, "{wrong}");
        }
    }
}
