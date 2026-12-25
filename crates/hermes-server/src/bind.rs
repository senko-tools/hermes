//! Opening the listening sockets (#88).
//!
//! `::` is opened with `IPV6_V6ONLY` off, so one socket takes IPv4 and IPv6 on every system,
//! also where the system's default says otherwise (Linux `net.ipv6.bindv6only = 1`, some Docker
//! setups, BSDs). Next to `0.0.0.0` in the same list it takes IPv6 only, as the two would
//! otherwise both want IPv4. Where IPv6 cannot be opened at all, `::` falls back to `0.0.0.0` with a log
//! line, so the default works on IPv4-only hosts. TCP (HTTPS) and UDP (QUIC voice) use the same
//! addresses.

use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};

use socket2::{Domain, Protocol, Socket, Type};
use tokio::net::TcpListener;

use crate::config::Config;

/// The backlog of a listening TCP socket (as tokio and std use).
const BACKLOG: i32 = 1024;

/// Whether `::` in `ips` takes IPv6 only: when `0.0.0.0` is there too.
pub fn v6_only(ips: &[IpAddr]) -> bool {
    ips.contains(&IpAddr::V4(Ipv4Addr::UNSPECIFIED))
}

fn socket(addr: SocketAddr, v6_only: bool, kind: Type, protocol: Protocol) -> io::Result<Socket> {
    let socket = Socket::new(Domain::for_address(addr), kind, Some(protocol))?;
    if addr.is_ipv6() && addr.ip().is_unspecified() {
        socket.set_only_v6(v6_only)?;
    }
    // As tokio does: a restarted server can listen again at once on unix. On Windows the
    // option would let another program take the port too.
    #[cfg(not(windows))]
    if kind == Type::STREAM {
        socket.set_reuse_address(true)?;
    }
    socket.set_nonblocking(true)?;
    socket.bind(&addr.into())?;
    Ok(socket)
}

/// A listening TCP socket on `addr` (see [`v6_only`]). Must be called inside a tokio runtime.
pub fn tcp(addr: SocketAddr, v6_only: bool) -> io::Result<TcpListener> {
    let socket = socket(addr, v6_only, Type::STREAM, Protocol::TCP)?;
    socket.listen(BACKLOG)?;
    TcpListener::from_std(socket.into())
}

/// A UDP socket on `addr` (see [`v6_only`]), for QUIC.
pub fn udp(addr: SocketAddr, v6_only: bool) -> io::Result<std::net::UdpSocket> {
    Ok(socket(addr, v6_only, Type::DGRAM, Protocol::UDP)?.into())
}

/// The TCP listeners for `network.bind` and `network.port`, with the address each listens on.
/// `::` that cannot be opened falls back to `0.0.0.0` (unless that is in the list too). Must be
/// called inside a tokio runtime.
pub fn listen(config: &Config) -> Result<Vec<(SocketAddr, TcpListener)>, String> {
    listen_on(&config.network.bind.addrs(), config.network.port)
}

/// Why `addr` can't be listened on, and what to do.
pub fn refused(addr: SocketAddr, err: &io::Error) -> String {
    let port = addr.port();
    match err.kind() {
        io::ErrorKind::AddrInUse => format!(
            "port {port} is already in use by another program (or Hermes is running already): \
             stop that one, or choose another network.port"
        ),
        io::ErrorKind::PermissionDenied => format!(
            "this account may not use port {port}: choose a network.port above 1023, or allow \
             it (on Linux the service needs CAP_NET_BIND_SERVICE)"
        ),
        io::ErrorKind::AddrNotAvailable => format!(
            "{} is not an address of this machine: check network.bind",
            addr.ip()
        ),
        _ => format!("could not listen on {addr}: {err}"),
    }
}

fn listen_on(ips: &[IpAddr], port: u16) -> Result<Vec<(SocketAddr, TcpListener)>, String> {
    let any_v4 = IpAddr::V4(Ipv4Addr::UNSPECIFIED);
    let only = v6_only(ips);
    let mut out = Vec::new();
    for &ip in ips {
        let addr = SocketAddr::new(ip, port);
        match tcp(addr, only) {
            Ok(listener) => out.push((addr, listener)),
            Err(err) if ip.is_ipv6() && ip.is_unspecified() && !only => {
                let fallback = SocketAddr::new(any_v4, port);
                tracing::warn!(
                    "could not listen on {addr} ({err}); IPv6 seems off on this host, listening \
                     on {fallback} (IPv4 only) instead"
                );
                let listener = tcp(fallback, false).map_err(|err| refused(fallback, &err))?;
                out.push((fallback, listener));
            }
            Err(err) => return Err(refused(addr, &err)),
        }
    }
    Ok(out)
}

/// `addr` with an IPv4-mapped IPv6 address (`::ffff:a.b.c.d`, how a socket on `::` sees IPv4
/// clients) as the IPv4 address it is.
pub fn canonical(addr: SocketAddr) -> SocketAddr {
    SocketAddr::new(addr.ip().to_canonical(), addr.port())
}

/// Several TCP listeners as one, for axum: each accepts in a task of its own.
pub struct Listeners {
    local_addr: SocketAddr,
    accepted: tokio::sync::mpsc::Receiver<(tokio::net::TcpStream, SocketAddr)>,
    tasks: Vec<tokio::task::JoinHandle<()>>,
}

impl Listeners {
    /// Must be called inside a tokio runtime. `local_addr` is the first listener's.
    pub fn new(listeners: Vec<TcpListener>) -> io::Result<Self> {
        let local_addr = listeners
            .first()
            .ok_or_else(|| io::Error::other("nothing to listen on"))?
            .local_addr()?;
        let (tx, accepted) = tokio::sync::mpsc::channel(64);
        let tasks = listeners
            .into_iter()
            .map(|mut listener| {
                let tx = tx.clone();
                tokio::spawn(async move {
                    loop {
                        // axum's impl retries accept errors (e.g. too many open files).
                        let (stream, addr) = axum::serve::Listener::accept(&mut listener).await;
                        // An IPv4 client of `::` arrives as `::ffff:a.b.c.d`: limits, proxies
                        // and logs see its IPv4 address.
                        let addr = canonical(addr);
                        if tx.send((stream, addr)).await.is_err() {
                            return;
                        }
                    }
                })
            })
            .collect();
        Ok(Listeners {
            local_addr,
            accepted,
            tasks,
        })
    }
}

impl Drop for Listeners {
    fn drop(&mut self) {
        for task in &self.tasks {
            task.abort();
        }
    }
}

impl axum::serve::Listener for Listeners {
    type Io = tokio::net::TcpStream;
    type Addr = SocketAddr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        match self.accepted.recv().await {
            Some(accepted) => accepted,
            // The accept tasks never end on their own.
            None => std::future::pending().await,
        }
    }

    fn local_addr(&self) -> io::Result<Self::Addr> {
        Ok(self.local_addr)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv6Addr;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    /// Whether this machine can use IPv6 at all (some CI runners cannot).
    fn has_ipv6() -> bool {
        std::net::TcpListener::bind("[::1]:0").is_ok()
    }

    async fn echo_once(listener: TcpListener) {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut buf = [0u8; 4];
        stream.read_exact(&mut buf).await.unwrap();
        stream.write_all(&buf).await.unwrap();
    }

    async fn ping(addr: SocketAddr) {
        let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
        stream.write_all(b"ping").await.unwrap();
        let mut buf = [0u8; 4];
        stream.read_exact(&mut buf).await.unwrap();
        assert_eq!(&buf, b"ping");
    }

    #[test]
    fn mapped_addresses_are_ipv4() {
        let mapped: SocketAddr = "[::ffff:192.0.2.1]:7700".parse().unwrap();
        assert_eq!(canonical(mapped), "192.0.2.1:7700".parse().unwrap());
        let six: SocketAddr = "[2001:db8::1]:7700".parse().unwrap();
        assert_eq!(canonical(six), six);
    }

    #[tokio::test]
    async fn any_v6_takes_ipv4_and_ipv6() {
        if !has_ipv6() {
            eprintln!("no IPv6 here; skipped");
            return;
        }
        let listener = tcp("[::]:0".parse().unwrap(), false).unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            let listener = listener;
            for _ in 0..2 {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut buf = [0u8; 4];
                stream.read_exact(&mut buf).await.unwrap();
                stream.write_all(&buf).await.unwrap();
            }
        });
        ping(SocketAddr::new(Ipv4Addr::LOCALHOST.into(), port)).await;
        ping(SocketAddr::new(Ipv6Addr::LOCALHOST.into(), port)).await;
        server.await.unwrap();
    }

    #[tokio::test]
    async fn udp_on_any_v6_takes_ipv4() {
        if !has_ipv6() {
            return;
        }
        let socket = udp("[::]:0".parse().unwrap(), false).unwrap();
        socket.set_nonblocking(false).unwrap();
        let port = socket.local_addr().unwrap().port();
        let client = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        client.send_to(b"hi", ("127.0.0.1", port)).unwrap();
        socket
            .set_read_timeout(Some(std::time::Duration::from_secs(2)))
            .unwrap();
        let mut buf = [0u8; 2];
        let (n, from) = socket.recv_from(&mut buf).unwrap();
        assert_eq!(
            (&buf[..n], from.port()),
            (&b"hi"[..], client.local_addr().unwrap().port())
        );
    }

    #[tokio::test]
    async fn a_list_listens_on_each_address() {
        // A free port, then both families on it: `::` must leave IPv4 to `0.0.0.0`.
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let mut ips: Vec<IpAddr> = vec![Ipv4Addr::UNSPECIFIED.into()];
        if has_ipv6() {
            ips.push(Ipv6Addr::UNSPECIFIED.into());
        }
        let listeners = listen_on(&ips, port).unwrap();
        assert_eq!(listeners.len(), ips.len());
        for (addr, listener) in listeners {
            let server = tokio::spawn(echo_once(listener));
            let to = if addr.is_ipv6() {
                Ipv6Addr::LOCALHOST.into()
            } else {
                IpAddr::from(Ipv4Addr::LOCALHOST)
            };
            ping(SocketAddr::new(to, port)).await;
            server.await.unwrap();
        }
    }
}
