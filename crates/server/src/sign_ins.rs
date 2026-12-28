//! How often somebody may try to sign in, for a server that the whole internet can reach through its
//! proxy, and who that is. Also what the log says about it.

use std::{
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

/// From one address in [`WHILE`]. Those that succeed count too, or somebody with an account could keep
/// everybody else waiting, because the server looks at one password at a time.
const TRIES: usize = 10;

const WHILE: Duration = Duration::from_secs(10 * 60);

/// Only those of the last [`WHILE`], so this does not grow for ever.
static TRIED: Mutex<Vec<(Option<IpAddr>, Instant)>> = Mutex::new(Vec::new());

/// Before anything of the body is read. What is refused without a look at the password is no try, or any
/// website could make those of its visitors, for example with pictures from `/login`.
pub async fn limit(mut request: Request, next: Next) -> Response {
    // Who changes a password or signs out others has to know it, so they could guess it there too.
    let is_let_through = match request.uri().path() {
        "/login" | "/sign-out" => !network::is_from_a_page(request.headers()),
        "/web/login" | "/web/password" | "/web/browsers/out" | "/web/devices/out" => {
            web::is_from_the_app(request.headers())
        }
        _ => false,
    };
    if is_let_through && request.method() == Method::POST {
        let address = address(request.headers());
        if !may_try(&mut lock(&TRIED), address, Instant::now()) {
            let later = [(RETRY_AFTER, WHILE.as_secs().to_string())];
            return (StatusCode::TOO_MANY_REQUESTS, later).into_response();
        }
        request.extensions_mut().insert(Caller(address));
    }
    next.run(request).await
}

/// Only there behind a proxy. Without one, whoever asks could make their address up.
#[derive(Clone, Copy)]
struct Caller(Option<IpAddr>);

/// How many wrong ones the log gets in [`WHILE`]. Strangers with many addresses could fill the disk
/// otherwise.
const LOGGED: usize = 50;

/// When the current [`WHILE`] began, and how many wrong ones there were after the first.
static WRONG: Mutex<Option<(Instant, usize)>> = Mutex::new(None);

/// Tells whoever runs the server who has signed in, and who could not. A name without an account stays
/// out, because some type their password there.
pub fn note(
    accounts: &Accounts,
    name: &str,
    device: &str,
    extensions: &Extensions,
    result: &Result<Token, Error>,
) {
    let from = match extensions.get::<Caller>() {
        Some(Caller(Some(address))) => format!(" from {address}"),
        _ => String::new(),
    };
    // Whoever asks chooses it, so it could be long, and look like other lines without the quotes.
    let device: String = device.chars().take(50).collect();
    let line = match result {
        Ok(_) => format!("signed in: {name:?}{from} with {device:?}"),
        Err(Error::Refused(Refusal::Denied)) => {
            let before = count(&mut lock(&WRONG), Instant::now());
            match before {
                ..LOGGED if accounts.has(name).unwrap_or(false) => {
                    format!("wrong password: {name:?}{from} with {device:?}")
                }
                ..LOGGED => format!("no such account{from} with {device:?}"),
                LOGGED => "more could not sign in, which is not logged for some minutes".into(),
                _ => return,
            }
        }
        Err(_) => return,
    };
    // Nobody is kept out because the log is gone.
    let _ = writeln!(io::stderr(), "{line}");
}

/// How many there were before this one in the same [`WHILE`].
fn count(counted: &mut Option<(Instant, usize)>, now: Instant) -> usize {
    match counted {
        Some((start, count)) if now.duration_since(*start) < WHILE => {
            *count += 1;
            *count
        }
        _ => {
            *counted = Some((now, 0));
            0
        }
    }
}

/// Notes the try if there may be one.
fn may_try(
    tried: &mut Vec<(Option<IpAddr>, Instant)>,
    address: Option<IpAddr>,
    now: Instant,
) -> bool {
    tried.retain(|(_, time)| now.duration_since(*time) < WHILE);
    let may = tried.iter().filter(|(it, _)| *it == address).count() < TRIES;
    if may {
        tried.push((address, now));
    }
    may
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
        let mut counted = None;
        for before in 0..100 {
            assert_eq!(count(&mut counted, start), before);
        }
        let almost = start + WHILE - Duration::from_secs(1);
        assert_eq!(count(&mut counted, almost), 100);
        assert_eq!(count(&mut counted, start + WHILE), 0);
    }

    #[test]
    fn one_address_does_not_lock_out_another() {
        let [one, other] = [from(&["203.0.113.7"]), from(&["203.0.113.8"])];
        let start = Instant::now();
        let mut tried = Vec::new();
        for _ in 0..TRIES {
            assert!(may_try(&mut tried, one, start));
        }
        for _ in 0..100 {
            assert!(!may_try(&mut tried, one, start));
        }
        assert!(may_try(&mut tried, other, start));
        // What was refused does not count, or a program that goes on trying would never get in again.
        let almost = start + WHILE - Duration::from_secs(1);
        assert!(!may_try(&mut tried, one, almost));
        assert!(may_try(&mut tried, one, start + WHILE));
        assert_eq!(tried.len(), 1);
    }
}
