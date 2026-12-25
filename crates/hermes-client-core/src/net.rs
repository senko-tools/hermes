//! Looking up a server's addresses, and which of them to try first.
//!
//! **Name lookups.** A DNS server that does not answer (measured 2026-11-21: a VPN adapter's DNS
//! server made Windows take 16 s for one lookup, then fall back to the next server for a while)
//! used to fail requests with "operation timed out", because the lookup ran inside the 5 s
//! connect timeout. Now every lookup of a name goes through [`lookup`], which
//! - answers from memory for [`FRESH_FOR`] after a lookup,
//! - then asks the system again, but when that takes longer than [`SLOW_LOOKUP`] it answers with
//!   the last addresses it knew while the lookup finishes in the background (the certificate is
//!   still checked, so an old address can only fail, never fool us),
//! - runs one system lookup per name at a time, whoever asks.
//!
//! Callers with a tight connect timeout look the name up first ([`warm`]), so the time a first
//! lookup takes (up to [`LOOKUP_TIMEOUT`]) is never counted against the connect.
//!
//! **Address order (#88).** The gateway and voice connect with Happy Eyeballs
//! ([`happy_connect`], RFC 8305): the first address, then after [`NEXT_ATTEMPT_AFTER`] the other
//! family's first beside it, and so on; the first to connect wins. The family that won goes first
//! for that host next time, for HTTPS too (through [`Resolver`], whose connector races the
//! families the same way), so a network whose IPv6 or IPv4 does not get through costs a quarter
//! of a second, not a timeout.

use crate::sync::LockAny;
use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use futures_util::FutureExt;
use futures_util::future::{BoxFuture, Shared};

/// How long a lookup's answer is used without asking the system again.
pub const FRESH_FOR: Duration = Duration::from_secs(60);
/// How long a lookup may take before the last known addresses are used instead.
pub const SLOW_LOOKUP: Duration = Duration::from_secs(1);
/// How long a lookup may take when no addresses are known yet.
pub const LOOKUP_TIMEOUT: Duration = Duration::from_secs(30);

type Lookup = Shared<BoxFuture<'static, Result<Vec<IpAddr>, String>>>;

#[derive(Clone)]
struct Known {
    addrs: Vec<IpAddr>,
    at: Instant,
}

#[derive(Default)]
struct Names {
    /// Name → its last answer.
    known: HashMap<String, Known>,
    /// Name → the system lookup running now, and when it started.
    running: HashMap<String, (Lookup, Instant)>,
}

static NAMES: LazyLock<Mutex<Names>> = LazyLock::new(Default::default);

fn lock_names() -> std::sync::MutexGuard<'static, Names> {
    NAMES.lock_any()
}

/// The system's answer for `host` now, and how long it took. Nothing is remembered: for
/// diagnostics, which want to see the lookup as it is.
pub async fn lookup_uncached(host: &str) -> (std::io::Result<Vec<IpAddr>>, Duration) {
    let started = Instant::now();
    let found = tokio::net::lookup_host((host, 0))
        .await
        .map(|addrs| dedup(addrs.map(|a| a.ip())));
    (found, started.elapsed())
}

fn dedup(ips: impl IntoIterator<Item = IpAddr>) -> Vec<IpAddr> {
    let mut out: Vec<IpAddr> = Vec::new();
    for ip in ips {
        if !out.contains(&ip) {
            out.push(ip);
        }
    }
    out
}

/// The system lookup of `key` that is running, or a new one. It runs in its own task, so it
/// finishes (and is remembered) also when nobody waits for it any more.
fn running_lookup(key: &str) -> (Lookup, Instant) {
    let mut names = lock_names();
    if let Some(running) = names.running.get(key) {
        return running.clone();
    }
    let host = key.to_owned();
    let task = tokio::spawn(async move {
        let (found, took) = lookup_uncached(&host).await;
        if took > SLOW_LOOKUP {
            tracing::info!(
                "looking up {host} took {} ms (a slow DNS server?)",
                took.as_millis()
            );
        }
        let mut names = lock_names();
        names.running.remove(&host);
        match found {
            Ok(addrs) if !addrs.is_empty() => {
                names.known.insert(
                    host,
                    Known {
                        addrs: addrs.clone(),
                        at: Instant::now(),
                    },
                );
                Ok(addrs)
            }
            Ok(_) => Err(format!("{host} has no address")),
            Err(err) => Err(err.to_string()),
        }
    });
    let lookup: Lookup = async move {
        task.await
            .unwrap_or_else(|err| Err(format!("the lookup stopped: {err}")))
    }
    .boxed()
    .shared();
    let running = (lookup, Instant::now());
    names.running.insert(key.to_owned(), running.clone());
    running
}

/// The addresses of the name `host` (an IP address is its own answer), in the system's order.
pub async fn lookup(host: &str) -> std::io::Result<Vec<IpAddr>> {
    let bare = host.trim_start_matches('[').trim_end_matches(']');
    if let Ok(ip) = bare.parse::<IpAddr>() {
        return Ok(vec![ip]);
    }
    let key = host.to_ascii_lowercase();
    let known = lock_names().known.get(&key).cloned();
    if let Some(known) = &known
        && known.at.elapsed() < FRESH_FOR
    {
        return Ok(known.addrs.clone());
    }
    let (lookup, started) = running_lookup(&key);
    let Some(known) = known else {
        return match tokio::time::timeout(LOOKUP_TIMEOUT, lookup).await {
            Ok(Ok(addrs)) => Ok(addrs),
            Ok(Err(err)) => Err(std::io::Error::other(err)),
            Err(_) => Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                format!(
                    "looking up {host} took longer than {} s",
                    LOOKUP_TIMEOUT.as_secs()
                ),
            )),
        };
    };
    // Whoever asks while a lookup is already slow gets the known addresses at once.
    let wait = SLOW_LOOKUP.saturating_sub(started.elapsed());
    match tokio::time::timeout(wait, lookup).await {
        Ok(Ok(addrs)) => Ok(addrs),
        Ok(Err(err)) => {
            tracing::info!("looking up {host} failed ({err}); using its last known addresses");
            Ok(known.addrs)
        }
        Err(_) => {
            tracing::debug!("looking up {host} is slow; using its last known addresses");
            Ok(known.addrs)
        }
    }
}

/// Looks `host` up now, so that a connect right after it finds the answer in memory instead of
/// spending its timeout on the lookup.
pub async fn warm(host: &str) -> std::io::Result<()> {
    lookup(host).await.map(|_| ())
}

/// How long an attempt gets before the next address is tried beside it (RFC 8305 suggests
/// 250 ms).
pub const NEXT_ATTEMPT_AFTER: Duration = Duration::from_millis(250);

/// Host → whether IPv6 won its last connect, so that family goes first next time.
static WINNER: LazyLock<Mutex<HashMap<String, bool>>> = LazyLock::new(Default::default);

fn winners() -> std::sync::MutexGuard<'static, HashMap<String, bool>> {
    WINNER.lock_any()
}

/// The address family that won `host`'s last connect: `Some(true)` for IPv6.
pub fn winner(host: &str) -> Option<bool> {
    winners().get(&host.to_ascii_lowercase()).copied()
}

/// A connect to `host` reached `addr`: its family goes first from now on. Addresses typed as
/// the host are not remembered.
pub fn connected(host: &str, addr: SocketAddr) {
    if host.trim_matches(['[', ']']).parse::<IpAddr>().is_ok() {
        return;
    }
    let before = winners().insert(host.to_ascii_lowercase(), addr.is_ipv6());
    if before.is_some_and(|v6| v6 != addr.is_ipv6()) {
        tracing::info!(
            "{host} answered over {} this time; trying that first from now on",
            family(addr.ip())
        );
    }
}

/// "IPv6" or "IPv4".
pub fn family(ip: IpAddr) -> &'static str {
    // An IPv4 address seen through a dual-stack socket is still IPv4.
    match ip {
        IpAddr::V6(v6) if v6.to_ipv4_mapped().is_none() => "IPv6",
        _ => "IPv4",
    }
}

/// A connect to `host` failed altogether. Only logged: which family goes first follows the
/// connects that work ([`connected`]).
pub fn connect_failed(host: &str, why: &str) {
    tracing::info!("connecting to {host} failed ({why})");
}

/// `addrs` without repeats, in the order to try them: the family that won `host`'s last
/// connect first (each family keeping the system's order), else as given.
pub fn order(host: &str, addrs: impl IntoIterator<Item = SocketAddr>) -> Vec<SocketAddr> {
    let mut out: Vec<SocketAddr> = Vec::new();
    for addr in addrs {
        if !out.contains(&addr) {
            out.push(addr);
        }
    }
    if let Some(v6) = winner(host) {
        // Stable: each family keeps the system's order.
        out.sort_by_key(|a| a.is_ipv6() != v6);
    }
    out
}

/// The order Happy Eyeballs tries `addrs` in: the families take turns, starting with the
/// first address's (RFC 8305 section 4).
fn interleave(addrs: &[SocketAddr]) -> Vec<SocketAddr> {
    let Some(first) = addrs.first() else {
        return Vec::new();
    };
    let (mut same, mut other): (Vec<SocketAddr>, Vec<SocketAddr>) =
        addrs.iter().partition(|a| a.is_ipv6() == first.is_ipv6());
    let mut out = Vec::with_capacity(addrs.len());
    same.reverse();
    other.reverse();
    loop {
        match (same.pop(), other.pop()) {
            (None, None) => return out,
            (a, b) => out.extend(a.into_iter().chain(b)),
        }
    }
}

/// Happy Eyeballs (RFC 8305): connects to one of `addrs` with `connect`, starting the next
/// address when the ones running have not answered after [`NEXT_ATTEMPT_AFTER`] (or right away
/// when one fails), the families taking turns. The first that connects wins, the others are
/// dropped, and its family goes first for `host` next time. Each attempt gets `each`.
/// On failure, every address with why it failed.
pub async fn happy_connect<T, F, Fut>(
    host: &str,
    addrs: &[SocketAddr],
    each: Duration,
    connect: F,
) -> Result<(SocketAddr, T), Vec<(SocketAddr, String)>>
where
    F: Fn(SocketAddr) -> Fut,
    Fut: std::future::Future<Output = Result<T, String>>,
{
    use futures_util::StreamExt;
    use futures_util::stream::FuturesUnordered;

    let attempt = |addr: SocketAddr| {
        let connecting = connect(addr);
        async move { (addr, tokio::time::timeout(each, connecting).await) }
    };
    let mut waiting = interleave(addrs).into_iter();
    let mut running = FuturesUnordered::new();
    let mut failed: Vec<(SocketAddr, String)> = Vec::new();
    loop {
        if running.is_empty() {
            match waiting.next() {
                Some(addr) => running.push(attempt(addr)),
                None => return Err(failed),
            }
        }
        let more = waiting.len() > 0;
        tokio::select! {
            Some((addr, result)) = running.next() => match result {
                Ok(Ok(done)) => {
                    if !failed.is_empty() {
                        let why: Vec<String> =
                            failed.iter().map(|(a, e)| format!("{a}: {e}")).collect();
                        tracing::debug!("{host}: {addr} answered after {}", why.join("; "));
                    }
                    connected(host, addr);
                    return Ok((addr, done));
                }
                Ok(Err(err)) => {
                    failed.push((addr, err));
                    if let Some(next) = waiting.next() {
                        running.push(attempt(next));
                    }
                }
                Err(_) => {
                    failed.push((addr, "timed out".to_owned()));
                    if let Some(next) = waiting.next() {
                        running.push(attempt(next));
                    }
                }
            },
            () = tokio::time::sleep(NEXT_ATTEMPT_AFTER), if more => {
                if let Some(next) = waiting.next() {
                    running.push(attempt(next));
                }
            }
        }
    }
}

/// The addresses of `host`:`port` (see [`lookup`]), in [`order`].
pub async fn resolve(host: &str, port: u16) -> std::io::Result<Vec<SocketAddr>> {
    let found = lookup(host).await?;
    let addrs = order(host, found.into_iter().map(|ip| SocketAddr::new(ip, port)));
    tracing::debug!("{host} resolves to {addrs:?}");
    Ok(addrs)
}

/// Connects a TCP stream to `host`:`port` with [`happy_connect`], giving each address `each`
/// to answer.
pub async fn connect_tcp(
    host: &str,
    port: u16,
    each: Duration,
) -> std::io::Result<tokio::net::TcpStream> {
    let addrs = resolve(host, port).await?;
    let connect = |addr: SocketAddr| async move {
        tokio::net::TcpStream::connect(addr)
            .await
            .map_err(|e| e.to_string())
    };
    match happy_connect(host, &addrs, each, connect).await {
        Ok((_, stream)) => Ok(stream),
        Err(failed) => {
            let why = if failed.is_empty() {
                format!("{host} has no address")
            } else {
                failed
                    .iter()
                    .map(|(a, e)| format!("{a}: {e}"))
                    .collect::<Vec<_>>()
                    .join("; ")
            };
            connect_failed(host, &why);
            Err(std::io::Error::new(std::io::ErrorKind::TimedOut, why))
        }
    }
}

/// reqwest's name lookup through [`resolve`], so HTTPS follows the same preference.
#[derive(Debug, Default, Clone, Copy)]
pub struct Resolver;

impl reqwest::dns::Resolve for Resolver {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        let host = name.as_str().to_owned();
        Box::pin(async move {
            // reqwest fills in the URL's port.
            let addrs = resolve(&host, 0).await?;
            let addrs: reqwest::dns::Addrs = Box::new(addrs.into_iter());
            Ok(addrs)
        })
    }
}

/// [`Resolver`] that knows only addresses on the internet: a public name can be made to point
/// into the home network, and what a stranger's link asks for must not get there.
#[derive(Debug, Default, Clone, Copy)]
pub struct PublicResolver;

impl reqwest::dns::Resolve for PublicResolver {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        let host = name.as_str().to_owned();
        Box::pin(async move {
            let addrs = only_public(resolve(&host, 0).await?)?;
            let addrs: reqwest::dns::Addrs = Box::new(addrs.into_iter());
            Ok(addrs)
        })
    }
}

fn only_public(mut addrs: Vec<SocketAddr>) -> std::io::Result<Vec<SocketAddr>> {
    addrs.retain(|a| public(a.ip()));
    if addrs.is_empty() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "the name points into a local network",
        ));
    }
    Ok(addrs)
}

/// Whether `ip` is an address on the internet: not this computer, a local network, or a range
/// for special uses.
pub fn public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => {
            let [a, b, ..] = ip.octets();
            !(ip.is_loopback()
                || ip.is_private()
                || ip.is_link_local()
                || ip.is_multicast()
                || ip.is_broadcast()
                || ip.is_documentation()
                // This network, and everything reserved.
                || a == 0
                || a >= 240
                // 100.64.0.0/10, shared address space.
                || (a == 100 && b & 0xc0 == 64)
                // 198.18.0.0/15, benchmarks.
                || (a == 198 && b & 0xfe == 18))
        }
        IpAddr::V6(ip) => {
            let s = ip.segments();
            let v4 = |high: u16, low: u16| {
                public(IpAddr::V4((u32::from(high) << 16 | u32::from(low)).into()))
            };
            match s {
                // An IPv4 address in another form: mapped, compatible (with `::` and `::1`),
                // NAT64 and 6to4.
                [0, 0, 0, 0, 0, 0xffff | 0, high, low] => v4(high, low),
                [0x64, 0xff9b, 0, 0, 0, 0, high, low] => v4(high, low),
                [0x2002, high, low, ..] => v4(high, low),
                // Only 2000::/3 is given out; unique local, link local and multicast are not in
                // it. 2001:db8::/32 is for documentation.
                [0x2001, 0xdb8, ..] => false,
                [first, ..] => first & 0xe000 == 0x2000,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_that_points_home_is_not_followed() {
        let home = [
            "127.0.0.1",
            "10.1.2.3",
            "192.168.1.1",
            "172.16.0.1",
            "169.254.1.1",
            "100.64.0.1",
            "0.0.0.0",
            "224.0.0.1",
            "::1",
            "::",
            "fe80::1",
            "fd00::1",
            "::ffff:192.168.1.1",
            "64:ff9b::c0a8:101",
            "2002:c0a8:101::1",
            "ff02::1",
        ];
        for ip in home {
            assert!(!public(ip.parse().unwrap()), "{ip}");
        }
        for ip in [
            "1.1.1.1",
            "100.128.0.1",
            "2606:4700:4700::1111",
            "::ffff:1.1.1.1",
        ] {
            assert!(public(ip.parse().unwrap()), "{ip}");
        }
        let mixed = vec![addr("192.168.1.1:0"), addr("1.1.1.1:0")];
        assert_eq!(only_public(mixed).unwrap(), [addr("1.1.1.1:0")]);
        assert!(only_public(vec![addr("[fd00::1]:0")]).is_err());
    }

    fn addr(s: &str) -> SocketAddr {
        s.parse().unwrap()
    }

    #[test]
    fn the_winning_family_goes_first() {
        let host = "order-test.example";
        let list = [
            addr("[2001:db8::1]:7700"),
            addr("[2001:db8::2]:7700"),
            addr("192.0.2.1:7700"),
            addr("[2001:db8::1]:7700"),
            addr("192.0.2.2:7700"),
        ];
        assert_eq!(
            order(host, list),
            vec![list[0], list[1], list[2], list[4]],
            "the system's order, without repeats"
        );
        connected("ORDER-test.example", list[2]);
        assert_eq!(
            order(host, list),
            vec![list[2], list[4], list[0], list[1]],
            "IPv4 first, each family in its order; names ignore case"
        );
        connected(host, list[1]);
        assert_eq!(order(host, list)[0], list[0], "IPv6 won again");
    }

    #[test]
    fn addresses_are_not_remembered() {
        connected("192.0.2.9", addr("192.0.2.9:1"));
        connected("[2001:db8::9]", addr("[2001:db8::9]:1"));
        assert_eq!(winner("192.0.2.9"), None);
        assert_eq!(winner("[2001:db8::9]"), None);
    }

    #[test]
    fn families_take_turns() {
        let (s1, s2, s3) = (
            addr("[2001:db8::1]:1"),
            addr("[2001:db8::2]:1"),
            addr("[2001:db8::3]:1"),
        );
        let (f1, f2) = (addr("192.0.2.1:1"), addr("192.0.2.2:1"));
        assert_eq!(interleave(&[s1, s2, s3, f1, f2]), vec![s1, f1, s2, f2, s3]);
        assert_eq!(interleave(&[f1, s1]), vec![f1, s1]);
        assert_eq!(interleave(&[f1]), vec![f1]);
        assert!(interleave(&[]).is_empty());
        assert_eq!(family("::ffff:192.0.2.1".parse().unwrap()), "IPv4");
        assert_eq!(family("2001:db8::1".parse().unwrap()), "IPv6");
    }

    /// A fake connector: `hang` never answers, `refuse` fails at once, the rest connect after
    /// `delay`.
    fn fake(
        hang: Vec<SocketAddr>,
        refuse: Vec<SocketAddr>,
        delay: Duration,
    ) -> impl Fn(SocketAddr) -> BoxFuture<'static, Result<SocketAddr, String>> {
        move |a| {
            let (hang, refuse) = (hang.contains(&a), refuse.contains(&a));
            async move {
                if hang {
                    std::future::pending::<()>().await;
                }
                if refuse {
                    return Err("refused".to_owned());
                }
                tokio::time::sleep(delay).await;
                Ok(a)
            }
            .boxed()
        }
    }

    #[tokio::test]
    async fn timing_ipv6_that_hangs_costs_a_quarter_second() {
        let (six, four) = (addr("[2001:db8::1]:7700"), addr("192.0.2.1:7700"));
        let started = tokio::time::Instant::now();
        let (won, _) = happy_connect(
            "hangs.example",
            &[six, four],
            Duration::from_secs(10),
            fake(vec![six], vec![], Duration::from_millis(20)),
        )
        .await
        .unwrap();
        assert_eq!(won, four);
        let took = started.elapsed();
        assert!(took >= NEXT_ATTEMPT_AFTER, "{took:?}");
        assert!(took < Duration::from_secs(1), "{took:?}");
        assert_eq!(winner("hangs.example"), Some(false));
    }

    #[tokio::test]
    async fn timing_a_refusal_starts_the_next_address_at_once() {
        let (four, six) = (addr("192.0.2.1:7700"), addr("[2001:db8::1]:7700"));
        let started = tokio::time::Instant::now();
        let (won, _) = happy_connect(
            "refuses.example",
            &[four, six],
            Duration::from_secs(10),
            fake(vec![], vec![four], Duration::from_millis(20)),
        )
        .await
        .unwrap();
        assert_eq!(won, six);
        assert!(started.elapsed() < NEXT_ATTEMPT_AFTER);
        assert_eq!(winner("refuses.example"), Some(true));
    }

    #[tokio::test]
    async fn the_first_to_connect_wins() {
        let (six, four) = (addr("[2001:db8::1]:7700"), addr("192.0.2.1:7700"));
        let (won, _) = happy_connect(
            "both.example",
            &[six, four],
            Duration::from_secs(10),
            fake(vec![], vec![], Duration::from_millis(50)),
        )
        .await
        .unwrap();
        assert_eq!(
            won, six,
            "the first address answers before the other starts"
        );
    }

    #[tokio::test]
    async fn every_failure_is_reported() {
        let (six, four) = (addr("[2001:db8::1]:7700"), addr("192.0.2.1:7700"));
        let failed = happy_connect(
            "down.example",
            &[six, four],
            Duration::from_millis(300),
            fake(vec![six], vec![four], Duration::ZERO),
        )
        .await
        .unwrap_err();
        assert_eq!(failed.len(), 2);
        assert!(failed.contains(&(four, "refused".to_owned())));
        assert!(failed.contains(&(six, "timed out".to_owned())));
        assert!(
            happy_connect(
                "none.example",
                &[],
                Duration::from_secs(1),
                fake(vec![], vec![], Duration::ZERO)
            )
            .await
            .unwrap_err()
            .is_empty()
        );
    }

    /// `host` was last found at `ips` `age` ago, and a lookup that never answers started
    /// `running_for` ago.
    fn stuck(host: &str, ips: &[IpAddr], age: Duration, running_for: Duration) {
        let never: Lookup = std::future::pending().boxed().shared();
        let now = Instant::now();
        let mut names = lock_names();
        names.known.insert(
            host.to_owned(),
            Known {
                addrs: ips.to_vec(),
                at: now - age,
            },
        );
        names
            .running
            .insert(host.to_owned(), (never, now - running_for));
    }

    #[tokio::test]
    async fn a_fresh_answer_is_used_without_asking() {
        let ip: IpAddr = "192.0.2.10".parse().unwrap();
        stuck("fresh.example", &[ip], Duration::ZERO, Duration::ZERO);
        let started = Instant::now();
        assert_eq!(lookup("FRESH.example").await.unwrap(), vec![ip]);
        assert!(started.elapsed() < Duration::from_millis(100));
    }

    #[tokio::test]
    async fn a_slow_lookup_falls_back_to_the_last_known_addresses() {
        let ip: IpAddr = "192.0.2.11".parse().unwrap();
        let old = FRESH_FOR * 2;
        stuck("slow.example", &[ip], old, Duration::ZERO);
        let started = Instant::now();
        assert_eq!(lookup("slow.example").await.unwrap(), vec![ip]);
        let took = started.elapsed();
        assert!(took >= SLOW_LOOKUP - Duration::from_millis(50), "{took:?}");
        assert!(took < SLOW_LOOKUP * 3, "{took:?}");

        // Once the lookup is already slow, the next caller does not wait again.
        stuck("slower.example", &[ip], old, SLOW_LOOKUP * 2);
        let started = Instant::now();
        assert_eq!(lookup("slower.example").await.unwrap(), vec![ip]);
        assert!(started.elapsed() < Duration::from_millis(100));
    }

    #[tokio::test]
    async fn addresses_are_their_own_answer() {
        assert_eq!(
            resolve("[2001:db8::5]", 7700).await.unwrap(),
            vec![addr("[2001:db8::5]:7700")]
        );
        assert_eq!(
            resolve("192.0.2.5", 7700).await.unwrap(),
            vec![addr("192.0.2.5:7700")]
        );
    }

    #[tokio::test]
    async fn a_real_lookup_is_remembered() {
        let first = lookup("localhost").await.unwrap();
        assert!(!first.is_empty());
        assert!(lock_names().known.contains_key("localhost"));
        assert!(!lock_names().running.contains_key("localhost"));
    }

    #[tokio::test]
    async fn tcp_skips_an_address_that_does_not_answer() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        // localhost may resolve to ::1 first, where nothing listens: refused, then 127.0.0.1.
        let stream = connect_tcp("localhost", port, Duration::from_secs(2))
            .await
            .unwrap();
        assert_eq!(stream.peer_addr().unwrap().port(), port);
    }
}
