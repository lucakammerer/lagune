//! How often somebody may try to sign in, for a server that the whole internet can reach through its
//! proxy.

use std::{
    net::{IpAddr, Ipv6Addr},
    sync::Mutex,
    time::{Duration, Instant},
};

use axum::{
    extract::Request,
    http::{HeaderMap, Method, StatusCode, header::RETRY_AFTER},
    middleware::Next,
    response::{IntoResponse, Response},
};

use crate::{lock, network, web};

/// From one address in [`WHILE`]. Those that succeed count too, or somebody with an account could keep
/// everybody else waiting, because the server looks at one password at a time.
const TRIES: usize = 10;

const WHILE: Duration = Duration::from_secs(10 * 60);

/// Only those of the last [`WHILE`], so this does not grow for ever.
static TRIED: Mutex<Vec<(Option<IpAddr>, Instant)>> = Mutex::new(Vec::new());

/// Before anything of the body is read. What is refused without a look at the password is no try, or any
/// website could make those of its visitors, for example with pictures from `/login`.
pub async fn limit(request: Request, next: Next) -> Response {
    let is_let_through = match request.uri().path() {
        "/login" => !network::is_from_a_page(request.headers()),
        "/web/login" => web::is_from_the_app(request.headers()),
        _ => false,
    };
    if is_let_through
        && request.method() == Method::POST
        && !may_try(
            &mut lock(&TRIED),
            address(request.headers()),
            Instant::now(),
        )
    {
        let later = [(RETRY_AFTER, WHILE.as_secs().to_string())];
        return (StatusCode::TOO_MANY_REQUESTS, later).into_response();
    }
    next.run(request).await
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

/// Where the request comes from. The proxy adds that at the end of the header; whatever is before it
/// can be made up. Those without one count as one address.
fn address(headers: &HeaderMap) -> Option<IpAddr> {
    let last = headers.get_all("x-forwarded-for").iter().next_back()?;
    let last = last.to_str().ok()?.rsplit(',').next()?;
    let address: IpAddr = last.trim().parse().ok()?;
    Some(match address.to_canonical() {
        // Every connection has at least all of these, so they are one.
        IpAddr::V6(address) => Ipv6Addr::from_bits(address.to_bits() >> 64 << 64).into(),
        address => address,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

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
