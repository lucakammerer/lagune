//! How often somebody may try to sign in, for a server that the whole internet can reach through its
//! proxy, and who that is. Also what the log says about it.

use std::{
    collections::{BTreeMap, VecDeque},
    io::{self, Write},
    net::{IpAddr, Ipv6Addr},
    sync::{Mutex, OnceLock},
    time::{Duration, Instant},
};

use axum::{
    extract::Request,
    http::{Extensions, HeaderMap, HeaderName, Method, StatusCode, header::RETRY_AFTER},
    middleware::Next,
    response::{IntoResponse, Response},
};
use protocol::{Refusal, Token};

use crate::{Accounts, Error, lock, network, web};

/// From one address in [`WHILE`], and for the networks around it see [`networks`]. Those that succeed count
/// too, or somebody with an account could keep everybody else waiting, because the server looks at one
/// password at a time.
const TRIES: u32 = 10;

pub const WHILE: Duration = Duration::from_secs(10 * 60);

/// So many are remembered at once, which are 20 MB at most. After that, the oldest one is forgotten.
const MOST: usize = 100_000;

static TRIED: Mutex<Tried> = Mutex::new(Tried::new());

/// The tries of the last [`WHILE`], the oldest one first.
pub struct Tried {
    /// How many one address may have.
    most: u32,
    times: VecDeque<(Option<IpAddr>, Instant)>,
    /// How many of them are from each network, so that nobody has to look at all of them for the next one.
    counts: BTreeMap<Network, u32>,
}

/// Before anything of the body is read. What is refused without a look at the password is no try, or any
/// website could make those of its visitors, for example with pictures from `/login`.
pub async fn limit(mut request: Request, next: Next) -> Response {
    // Who changes a password or signs out others has to know it, so they could guess it there too.
    let is_let_through = match request.uri().path() {
        "/login" | "/sign-out" => !network::is_from_a_page(request.headers()),
        "/web/login"
        | "/web/password"
        | "/web/browsers/out"
        | "/web/devices/out"
        | "/web/second-factor"
        | "/web/second-factor/on"
        | "/web/second-factor/codes"
        | "/web/second-factor/off" => web::is_from_the_app(request.headers()),
        _ => false,
    };
    if !is_let_through || request.method() != Method::POST {
        return next.run(request).await;
    }
    let (address, now) = (address(request.headers()), Instant::now());
    if !lock(&TRIED).may_try(address, now) {
        return too_often();
    }
    request.extensions_mut().insert(Caller(address));
    let response = next.run(request).await;
    // Here only `turn_to_hash` says that, so nobody has looked at the password. Until then it counts, or
    // somebody could have more than the others under way at once.
    if response.status() == StatusCode::SERVICE_UNAVAILABLE {
        lock(&TRIED).give_back(address, now);
    }
    response
}

pub fn too_often() -> Response {
    let later = [(RETRY_AFTER, WHILE.as_secs().to_string())];
    (StatusCode::TOO_MANY_REQUESTS, later).into_response()
}

impl Tried {
    const fn new() -> Self {
        Self::with(TRIES)
    }

    pub const fn with(most: u32) -> Self {
        Self {
            most,
            times: VecDeque::new(),
            counts: BTreeMap::new(),
        }
    }

    /// Notes the try if there may be one.
    pub fn may_try(&mut self, address: Option<IpAddr>, now: Instant) -> bool {
        while let Some(&(oldest, time)) = self.times.front()
            && (now.duration_since(time) >= WHILE || self.times.len() >= MOST)
        {
            self.times.pop_front();
            self.forget(oldest);
        }
        let networks = networks(address);
        let may = networks.iter().all(|(network, times)| {
            let count = self.counts.get(network).copied().unwrap_or(0);
            count < self.most * times
        });
        if may {
            self.times.push_back((address, now));
            for (network, _) in networks {
                *self.counts.entry(network).or_default() += 1;
            }
        }
        may
    }

    /// The try of then was none, unless it is forgotten already.
    pub fn give_back(&mut self, address: Option<IpAddr>, then: Instant) {
        if let Some(index) = self.times.iter().rposition(|it| *it == (address, then)) {
            self.times.remove(index);
            self.forget(address);
        }
    }

    fn forget(&mut self, address: Option<IpAddr>) {
        for (network, _) in networks(address) {
            if let Some(count) = self.counts.get_mut(&network) {
                *count -= 1;
                if *count == 0 {
                    self.counts.remove(&network);
                }
            }
        }
    }
}

/// Only there behind a proxy. Without one, whoever asks could make their address up.
#[derive(Clone, Copy)]
struct Caller(Option<IpAddr>);

/// How many of the same wrong ones the log gets in [`WHILE`] for each account, and for all names without
/// one together. Strangers with many addresses could fill the disk otherwise.
const LOGGED: usize = 50;

static WRONG: Mutex<Wrong> = Mutex::new(Wrong::new());

/// For each account and what was wrong, as the log says it, when its current [`WHILE`] began, and how many
/// there were after the first. So wrong passwords do not hide somebody who has the right one and guesses the
/// code. All other names are one, so that those hide nobody who guesses the password of an account.
type Wrong = BTreeMap<String, (Instant, usize)>;

/// Tells whoever runs the server who has signed in, and who could not. A name without an account stays
/// out, because some type their password there.
pub fn note(
    accounts: &Accounts,
    name: &str,
    device: &str,
    extensions: &Extensions,
    result: &Result<Token, Error>,
) {
    // Whoever asks chooses it, so it could be long, and look like other lines without the quotes.
    let device: String = device.chars().take(50).collect();
    let place = format!("{} with {device:?}", from(extensions));
    match result {
        Ok(_) => log(&format!("signed in: {name:?}{place}")),
        Err(error) => note_wrong(accounts, name, &place, error),
    }
}

/// The same for somebody who is signed in and changes something for which the account may need a code. `done`
/// is what the log says if it was done. `None` in `result` is a wrong password, which it leaves out here.
pub fn note_change<T>(
    accounts: &Accounts,
    name: &str,
    done: Option<&str>,
    extensions: &Extensions,
    result: &Result<Option<T>, Error>,
) {
    let from = from(extensions);
    match (result, done) {
        (Ok(Some(_)), Some(done)) => log(&format!("{done}: {name:?}{from}")),
        // Nobody has looked at the password, because this browser was signed out meanwhile.
        (Ok(_) | Err(Error::Refused(Refusal::Denied)), _) => {}
        (Err(error), _) => note_wrong(accounts, name, &format!("{from} in the settings"), error),
    }
}

fn note_wrong(accounts: &Accounts, name: &str, place: &str, error: &Error) {
    let wrong = match error {
        Error::Refused(Refusal::Denied) => "wrong password",
        Error::Refused(Refusal::WrongCode) => "right password, wrong code",
        Error::Refused(Refusal::TwoCodes) => "right password, one code after too many wrong ones",
        Error::CodeNeeded => "right password, still without a code",
        _ => return,
    };
    let what = match accounts.has(name).unwrap_or(false) {
        true => format!("{wrong}: {name:?}"),
        false => "no such account".into(),
    };
    let more = "and more of these are not logged for some minutes";
    let before = count(&mut lock(&WRONG), &what, Instant::now());
    match before {
        ..LOGGED => log(&format!("{what}{place}")),
        LOGGED => log(&format!("{what}, {more}")),
        _ => {}
    }
}

fn from(extensions: &Extensions) -> String {
    match extensions.get::<Caller>() {
        Some(Caller(Some(address))) => format!(" from {address}"),
        _ => String::new(),
    }
}

/// Nobody is kept out because the log is gone.
fn log(line: &str) {
    let _ = writeln!(io::stderr(), "{line}");
}

/// How many there were before this one in the same [`WHILE`].
fn count(wrong: &mut Wrong, what: &str, now: Instant) -> usize {
    match wrong.get_mut(what) {
        Some((start, count)) if now.duration_since(*start) < WHILE => {
            *count += 1;
            *count
        }
        _ => {
            wrong.insert(what.into(), (now, 0));
            0
        }
    }
}

/// The header with the address of whoever asks, if it is not `x-forwarded-for`.
static HEADER: OnceLock<HeaderName> = OnceLock::new();

/// Another header from now on, for a server behind two proxies: the one next to it only knows the other
/// one, which has to say who asked it. Whoever gets around that one can make it up.
pub fn believe(header: &str) -> io::Result<()> {
    let header = header.parse().map_err(io::Error::other)?;
    let _ = HEADER.set(header);
    Ok(())
}

/// Where the request comes from. The proxy adds that at the end of the header; whatever is before it
/// can be made up. Those without an address count as one.
pub fn address(headers: &HeaderMap) -> Option<IpAddr> {
    let default = HeaderName::from_static("x-forwarded-for");
    last_address(headers, HEADER.get().unwrap_or(&default))
}

fn last_address(headers: &HeaderMap, header: &HeaderName) -> Option<IpAddr> {
    let last = headers.get_all(header).iter().next_back()?;
    let address: IpAddr = last
        .to_str()
        .ok()?
        .rsplit(',')
        .next()?
        .trim()
        .parse()
        .ok()?;
    Some(match address.to_canonical() {
        // Every connection has at least all of these, so they are one.
        IpAddr::V6(address) => Ipv6Addr::from_bits((address.to_bits() >> 64) << 64).into(),
        address => address,
    })
}

/// The first one of some addresses, and how many bits of it all of them have.
pub type Network = (Option<IpAddr>, u32);

/// The networks that an [`address`] is in, the smallest first, and how many times as much as one address
/// each of them may have. Whoever has an address of version 6 often has thousands of networks of the size
/// that counts as one address, and some companies even give a whole /48 to everybody.
pub fn networks(address: Option<IpAddr>) -> Vec<(Network, u32)> {
    match address {
        Some(IpAddr::V6(address)) => [(64, 1), (48, 4), (32, 16)]
            .map(|(bits, times)| {
                let rest = 128 - bits;
                let first = Ipv6Addr::from_bits((address.to_bits() >> rest) << rest);
                ((Some(first.into()), bits), times)
            })
            .into(),
        _ => vec![((address, 32), 1)],
    }
}

#[cfg(test)]
mod tests {
    use std::net::Ipv4Addr;

    use super::*;

    #[test]
    fn networks_of_one_line_have_a_limit_together() {
        let networks = |address| networks(from(&[address]));
        let [one, same, other] = ["2001:db8:1:2::1", "2001:db8:1:3::1", "2001:db8:2:2::1"];
        let [one, same, other] = [one, same, other].map(networks);
        assert_ne!(one[0], same[0]);
        assert_eq!(one[1..], same[1..]);
        assert_ne!(one[1], other[1]);
        assert_eq!(one[2], other[2]);
        assert_eq!(networks("203.0.113.7").len(), 1);
    }

    fn from(lines: &[&'static str]) -> Option<IpAddr> {
        let mut headers = HeaderMap::new();
        for line in lines {
            headers.append("x-forwarded-for", line.parse().unwrap());
        }
        address(&headers)
    }

    #[test]
    fn only_what_the_proxy_adds_counts() {
        let real = from(&["203.0.113.7"]);
        assert!(real.is_some());
        assert_eq!(from(&["198.51.100.1, 203.0.113.7"]), real);
        assert_eq!(from(&["198.51.100.1", "203.0.113.7"]), real);
        assert_eq!(from(&["::ffff:203.0.113.7"]), real);
        assert_ne!(from(&["203.0.113.8"]), real);
        assert_eq!(from(&["2001:db8:1:2::1"]), from(&["2001:db8:1:2:3:4:5:6"]));
        assert_ne!(from(&["2001:db8:1:2::1"]), from(&["2001:db8:1:3::1"]));
        assert_eq!(from(&[]), None);
        assert_eq!(from(&["203.0.113.7, nonsense"]), None);
    }

    #[test]
    fn behind_two_proxies_another_header_counts() {
        let mut headers = HeaderMap::new();
        headers.insert("x-forwarded-for", "203.0.113.9".parse().unwrap());
        let other = HeaderName::from_static("cf-connecting-ip");
        // Without it all count as one, whatever the first one says.
        assert_eq!(last_address(&headers, &other), None);
        headers.insert("cf-connecting-ip", "2001:db8:1:2::1".parse().unwrap());
        let expected = "2001:db8:1:2::".parse().ok();
        assert_eq!(last_address(&headers, &other), expected);
    }

    #[test]
    fn the_log_gets_only_some_until_later() {
        let start = Instant::now();
        let mut wrong = Wrong::new();
        for before in 0..100 {
            assert_eq!(count(&mut wrong, "no such account", start), before);
        }
        let almost = start + WHILE - Duration::from_secs(1);
        assert_eq!(count(&mut wrong, "no such account", almost), 100);
        // Made-up names hide nothing about an account, and one account nothing about another.
        for what in ["wrong password: \"ada\"", "wrong password: \"bob\""] {
            assert_eq!(count(&mut wrong, what, almost), 0);
        }
        assert_eq!(count(&mut wrong, "no such account", start + WHILE), 0);
    }

    #[test]
    fn one_address_does_not_lock_out_another() {
        let [one, other] = [from(&["203.0.113.7"]), from(&["203.0.113.8"])];
        let start = Instant::now();
        let mut tried = Tried::new();
        for _ in 0..TRIES {
            assert!(tried.may_try(one, start));
        }
        for _ in 0..100 {
            assert!(!tried.may_try(one, start));
        }
        assert!(tried.may_try(other, start));
        // What was refused does not count, or a program that goes on trying would never get in again.
        let almost = start + WHILE - Duration::from_secs(1);
        assert!(!tried.may_try(one, almost));
        assert!(tried.may_try(one, start + WHILE));
        assert_eq!((tried.times.len(), tried.counts.len()), (1, 1));
    }

    #[test]
    fn a_try_is_given_back_once() {
        let one = from(&["203.0.113.7"]);
        let start = Instant::now();
        let mut tried = Tried::new();
        for _ in 0..TRIES {
            assert!(tried.may_try(one, start));
        }
        tried.give_back(one, start);
        assert!(tried.may_try(one, start));
        assert!(!tried.may_try(one, start));
        // Those from the start are forgotten now, so none of them can be given back.
        assert!(tried.may_try(one, start + WHILE));
        tried.give_back(one, start);
        assert_eq!((tried.times.len(), tried.counts.len()), (1, 1));
    }

    /// `networks` of the size `bits`, each with an address of its own that tries once.
    fn tries_of(tried: &mut Tried, bits: u32, now: Instant) -> usize {
        let first: Ipv6Addr = "2001:db8::".parse().unwrap();
        let address = |number: u128| {
            let bits = first.to_bits() + (number << (128 - bits));
            Some(IpAddr::from(Ipv6Addr::from_bits(bits)))
        };
        let addresses = (0..1000).map(address);
        addresses.filter(|it| tried.may_try(*it, now)).count()
    }

    #[test]
    fn the_networks_around_an_address_have_a_limit_too() {
        let start = Instant::now();
        let mut tried = Tried::new();
        assert_eq!(tries_of(&mut tried, 64, start), 40);
        // The /48 from before is one of these, and has nothing left.
        assert_eq!(tries_of(&mut tried, 48, start), 120);
        assert!(tried.may_try(from(&["2001:db9::1"]), start));
        // The wider ones are forgotten with their tries.
        assert_eq!(tries_of(&mut tried, 48, start + WHILE), 160);
        assert_eq!(tried.times.len(), 160);
    }

    #[test]
    fn the_list_of_tries_does_not_grow_for_ever() {
        let now = Instant::now();
        let mut tried = Tried::new();
        for number in 0..MOST + 10 {
            let address = Ipv4Addr::from_bits(u32::try_from(number).unwrap());
            assert!(tried.may_try(Some(address.into()), now));
        }
        assert_eq!((tried.times.len(), tried.counts.len()), (MOST, MOST));
    }
}
