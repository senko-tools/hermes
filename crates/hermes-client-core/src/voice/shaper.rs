//! Debug builds only: a network shaper under the voice connection's UDP socket, so a poor link
//! (mobile data, a thin uplink) can be reproduced on one PC (#104).
//!
//! `HERMES_NET_SHAPE=up=5mbit,down=20mbit,rtt=80,jitter=20,loss=1,queue=150` (any subset) wraps
//! the socket quinn sends and receives on. Each direction is a bottleneck link: a rate limit
//! (a token bucket with no burst), a router queue of `queue` ms at that rate that drops what does
//! not fit (tail drop), random loss, and a delay line of half the round trip with jitter. QUIC's
//! own congestion control then sees a real bottleneck, as it would on the real link.

use std::collections::{BinaryHeap, VecDeque};
use std::fmt;
use std::io::{self, IoSliceMut};
use std::net::{IpAddr, SocketAddr};
use std::pin::Pin;
use std::sync::{Arc, Mutex, OnceLock};
use std::task::{Context, Poll, Waker};
use std::time::Duration;

use quinn::udp::{EcnCodepoint, RecvMeta, Transmit};
use quinn::{AsyncUdpSocket, Runtime, UdpPoller};
use tokio::sync::mpsc;
use tokio::time::Instant;

use crate::sync::LockAny;

/// The environment variable read once per process.
pub(super) const ENV: &str = "HERMES_NET_SHAPE";

/// Packets waiting in one direction's delay line (beyond it they are dropped).
const LINE_CAPACITY: usize = 16 * 1024;
/// Received packets released to quinn but not read yet (beyond it they are dropped).
const INBOX_CAPACITY: usize = 16 * 1024;
/// Router queue when `queue` is not given.
const DEFAULT_QUEUE: Duration = Duration::from_millis(150);
/// Big enough for one receive of the inner socket, GRO-coalesced datagrams included.
const RECV_BUFFER: usize = 128 * 1024;

/// What `HERMES_NET_SHAPE` asks for.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct Shape {
    /// Uplink rate in bit/s; `None` is unlimited.
    pub up_bps: Option<u64>,
    /// Downlink rate in bit/s; `None` is unlimited.
    pub down_bps: Option<u64>,
    /// Round trip added on top of the real one, half each way.
    pub rtt: Duration,
    /// The round trip varies by up to this either way (half of it in each direction).
    pub jitter: Duration,
    /// Percent of packets lost, in each direction.
    pub loss_percent: f64,
    /// The bottleneck's buffer, as time at the link's rate.
    pub queue: Duration,
    /// Jittered packets may overtake each other; off, each direction stays in order.
    pub reorder: bool,
}

impl Default for Shape {
    fn default() -> Self {
        Self {
            up_bps: None,
            down_bps: None,
            rtt: Duration::ZERO,
            jitter: Duration::ZERO,
            loss_percent: 0.0,
            queue: DEFAULT_QUEUE,
            reorder: false,
        }
    }
}

impl Shape {
    /// Parses `key=value` pairs separated by commas: `up`/`down` (`5mbit`, `500kbit`), `rtt`,
    /// `jitter` and `queue` (ms, `80` or `80ms`), `loss` (percent, `1` or `1%`), `reorder`
    /// (`1`/`0`).
    pub fn parse(input: &str) -> Result<Self, String> {
        let mut shape = Shape::default();
        let mut any = false;
        for part in input.split(',').map(str::trim).filter(|p| !p.is_empty()) {
            let (key, value) = part
                .split_once('=')
                .ok_or_else(|| format!("`{part}` is not key=value"))?;
            let (key, value) = (key.trim().to_ascii_lowercase(), value.trim());
            match key.as_str() {
                "up" => shape.up_bps = Some(parse_rate(value)?),
                "down" => shape.down_bps = Some(parse_rate(value)?),
                "rtt" => shape.rtt = parse_ms(value)?,
                "jitter" => shape.jitter = parse_ms(value)?,
                "queue" => shape.queue = parse_ms(value)?,
                "loss" => {
                    let loss: f64 = value
                        .trim_end_matches('%')
                        .trim()
                        .parse()
                        .map_err(|_| format!("loss `{value}` is not a percentage"))?;
                    if !(0.0..=100.0).contains(&loss) {
                        return Err(format!("loss `{value}` is not between 0 and 100"));
                    }
                    shape.loss_percent = loss;
                }
                "reorder" => {
                    shape.reorder = match value {
                        "1" | "true" | "on" | "yes" => true,
                        "0" | "false" | "off" | "no" => false,
                        _ => return Err(format!("reorder `{value}` is not 1 or 0")),
                    }
                }
                _ => return Err(format!("unknown key `{key}`")),
            }
            any = true;
        }
        if !any {
            return Err("nothing to shape".into());
        }
        Ok(shape)
    }

    /// The link from this PC to the server.
    fn up(&self) -> Link {
        Link::new(self.up_bps, self)
    }

    /// The link from the server to this PC.
    fn down(&self) -> Link {
        Link::new(self.down_bps, self)
    }
}

impl fmt::Display for Shape {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let rate = |bps: Option<u64>| match bps {
            None => "unlimited".to_owned(),
            Some(b) if b % 1_000_000 == 0 => format!("{} Mbit/s", b / 1_000_000),
            Some(b) if b % 1_000 == 0 => format!("{} kbit/s", b / 1_000),
            Some(b) => format!("{b} bit/s"),
        };
        write!(
            f,
            "up {}, down {}, rtt {} ms",
            rate(self.up_bps),
            rate(self.down_bps),
            self.rtt.as_millis()
        )?;
        if !self.jitter.is_zero() {
            write!(f, " ±{}", self.jitter.as_millis())?;
        }
        write!(
            f,
            ", loss {} %, queue {} ms",
            self.loss_percent,
            self.queue.as_millis()
        )?;
        if self.reorder {
            write!(f, ", reorder")?;
        }
        Ok(())
    }
}

fn parse_rate(value: &str) -> Result<u64, String> {
    let lower = value.to_ascii_lowercase();
    let (number, unit) = [("gbit", 1e9), ("mbit", 1e6), ("kbit", 1e3)]
        .iter()
        .find_map(|(suffix, unit)| lower.strip_suffix(suffix).map(|n| (n, *unit)))
        .ok_or_else(|| format!("rate `{value}` needs a unit: kbit, mbit or gbit"))?;
    let number: f64 = number
        .trim()
        .parse()
        .map_err(|_| format!("rate `{value}` is not a number"))?;
    let bps = number * unit;
    if !bps.is_finite() || bps < 1_000.0 {
        return Err(format!("rate `{value}` is below 1 kbit"));
    }
    Ok(bps as u64)
}

fn parse_ms(value: &str) -> Result<Duration, String> {
    let number = value.strip_suffix("ms").unwrap_or(value).trim();
    number
        .parse::<u64>()
        .map(Duration::from_millis)
        .map_err(|_| format!("`{value}` is not a whole number of milliseconds"))
}

/// The shape from `HERMES_NET_SHAPE`, read and logged once; `None` when unset or invalid.
pub(super) fn from_env() -> Option<Shape> {
    static SHAPE: OnceLock<Option<Shape>> = OnceLock::new();
    *SHAPE.get_or_init(|| {
        let value = std::env::var(ENV).ok()?;
        if value.trim().is_empty() {
            return None;
        }
        match Shape::parse(&value) {
            Ok(shape) => {
                tracing::info!("network shaper on: {shape}");
                Some(shape)
            }
            Err(e) => {
                tracing::warn!("{ENV} ignored: {e}");
                None
            }
        }
    })
}

/// A client endpoint bound to `bind` whose socket is shaped by `shape`.
pub(super) fn client_endpoint(bind: SocketAddr, shape: &Shape) -> io::Result<quinn::Endpoint> {
    let socket = std::net::UdpSocket::bind(bind)?;
    socket.set_nonblocking(true)?;
    let runtime = Arc::new(quinn::TokioRuntime);
    let inner = runtime.wrap_udp_socket(socket)?;
    let shaped = ShapedSocket::new(inner, shape);
    quinn::Endpoint::new_with_abstract_socket(
        quinn::EndpointConfig::default(),
        None,
        Arc::new(shaped),
        runtime,
    )
}

/// What a link does with one packet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Verdict {
    /// Comes out of the far end at this time.
    Deliver(Instant),
    /// The router's queue was full.
    QueueFull,
    /// Lost on the way.
    Lost,
}

/// One direction of the shaped path.
#[derive(Debug)]
struct Link {
    rate_bps: Option<u64>,
    queue: Duration,
    delay: Duration,
    /// Half-width of the uniform jitter.
    jitter: Duration,
    /// 0..1.
    loss: f64,
    reorder: bool,
    /// When the bottleneck has sent everything queued so far.
    busy_until: Option<Instant>,
    /// The latest delivery time handed out (keeps the order when `reorder` is off).
    last_out: Option<Instant>,
}

impl Link {
    fn new(rate_bps: Option<u64>, shape: &Shape) -> Self {
        Self {
            rate_bps,
            queue: shape.queue,
            delay: shape.rtt / 2,
            jitter: shape.jitter / 2,
            loss: shape.loss_percent / 100.0,
            reorder: shape.reorder,
            busy_until: None,
            last_out: None,
        }
    }

    /// Sends a packet of `len` bytes into the link at `now`. `loss_roll` is uniform in 0..1,
    /// `jitter_roll` uniform in -1..1.
    fn admit(&mut self, now: Instant, len: usize, loss_roll: f64, jitter_roll: f64) -> Verdict {
        let departs = match self.rate_bps {
            Some(rate) => {
                let start = self.busy_until.map_or(now, |busy| busy.max(now));
                if start - now > self.queue {
                    return Verdict::QueueFull;
                }
                let on_wire = Duration::from_secs_f64(len as f64 * 8.0 / rate as f64);
                self.busy_until = Some(start + on_wire);
                start + on_wire
            }
            None => now,
        };
        if loss_roll < self.loss {
            return Verdict::Lost;
        }
        let jitter = self.jitter.mul_f64(jitter_roll.abs().min(1.0));
        let mut at = if jitter_roll >= 0.0 {
            departs + self.delay + jitter
        } else {
            departs + self.delay.saturating_sub(jitter)
        };
        if !self.reorder {
            if let Some(last) = self.last_out {
                at = at.max(last);
            }
            self.last_out = Some(at);
        }
        Verdict::Deliver(at)
    }

    /// [`Link::admit`] with random rolls.
    fn admit_now(&mut self, len: usize) -> Verdict {
        let loss_roll = if self.loss > 0.0 {
            rand::random_range(0.0..1.0)
        } else {
            1.0
        };
        let jitter_roll = if self.jitter.is_zero() {
            0.0
        } else {
            rand::random_range(-1.0..=1.0)
        };
        self.admit(Instant::now(), len, loss_roll, jitter_roll)
    }
}

/// Packets ordered by release time (ties in arrival order).
struct DelayLine<T> {
    heap: BinaryHeap<Due<T>>,
    seq: u64,
}

struct Due<T> {
    at: Instant,
    seq: u64,
    item: T,
}

impl<T> PartialEq for Due<T> {
    fn eq(&self, other: &Self) -> bool {
        (self.at, self.seq) == (other.at, other.seq)
    }
}
impl<T> Eq for Due<T> {}
impl<T> PartialOrd for Due<T> {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}
impl<T> Ord for Due<T> {
    /// Reversed: the heap's top is the earliest.
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        (other.at, other.seq).cmp(&(self.at, self.seq))
    }
}

impl<T> DelayLine<T> {
    fn new() -> Self {
        Self {
            heap: BinaryHeap::new(),
            seq: 0,
        }
    }

    fn push(&mut self, at: Instant, item: T) {
        self.seq += 1;
        self.heap.push(Due {
            at,
            seq: self.seq,
            item,
        });
    }

    fn next_at(&self) -> Option<Instant> {
        self.heap.peek().map(|d| d.at)
    }

    fn pop_due(&mut self, now: Instant) -> Option<T> {
        if self.next_at()? <= now {
            self.heap.pop().map(|d| d.item)
        } else {
            None
        }
    }
}

/// Sleeps until `at`, or forever when there is nothing to wait for.
async fn sleep_until(at: Option<Instant>) {
    match at {
        Some(at) => tokio::time::sleep_until(at).await,
        None => std::future::pending().await,
    }
}

/// An outgoing datagram, copied out of quinn's buffer.
struct Outgoing {
    destination: SocketAddr,
    ecn: Option<EcnCodepoint>,
    src_ip: Option<IpAddr>,
    contents: Vec<u8>,
}

/// An incoming datagram on its way to quinn.
struct Incoming {
    addr: SocketAddr,
    ecn: Option<EcnCodepoint>,
    dst_ip: Option<IpAddr>,
    contents: Vec<u8>,
}

/// Released incoming datagrams and the task waiting for them (quinn's endpoint driver).
#[derive(Default)]
struct Inbox {
    packets: VecDeque<Incoming>,
    waker: Option<Waker>,
}

/// The shaped socket handed to quinn. Its tasks hold the real socket, not this, so dropping the
/// endpoint drops this and stops them.
struct ShapedSocket {
    inner: Arc<dyn AsyncUdpSocket>,
    up: Mutex<Link>,
    outgoing: mpsc::Sender<(Instant, Outgoing)>,
    inbox: Arc<Mutex<Inbox>>,
    tasks: [tokio::task::AbortHandle; 2],
}

impl fmt::Debug for ShapedSocket {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ShapedSocket")
            .field("inner", &self.inner)
            .finish_non_exhaustive()
    }
}

impl Drop for ShapedSocket {
    fn drop(&mut self) {
        for task in &self.tasks {
            task.abort();
        }
    }
}

impl ShapedSocket {
    /// Must be called inside a tokio runtime: it starts the send and receive tasks.
    fn new(inner: Arc<dyn AsyncUdpSocket>, shape: &Shape) -> Self {
        let (outgoing, line) = mpsc::channel(LINE_CAPACITY);
        let inbox = Arc::new(Mutex::new(Inbox::default()));
        let send = tokio::spawn(send_task(inner.clone(), line));
        let recv = tokio::spawn(recv_task(inner.clone(), shape.down(), inbox.clone()));
        Self {
            inner,
            up: Mutex::new(shape.up()),
            outgoing,
            inbox,
            tasks: [send.abort_handle(), recv.abort_handle()],
        }
    }
}

/// Sends each outgoing datagram on the real socket once its time comes.
async fn send_task(
    inner: Arc<dyn AsyncUdpSocket>,
    mut queued: mpsc::Receiver<(Instant, Outgoing)>,
) {
    let mut poller = inner.clone().create_io_poller();
    let mut line = DelayLine::new();
    let mut open = true;
    loop {
        if !open && line.next_at().is_none() {
            return;
        }
        tokio::select! {
            next = queued.recv(), if open => match next {
                Some((at, packet)) => line.push(at, packet),
                None => open = false,
            },
            () = sleep_until(line.next_at()) => {
                while let Some(packet) = line.pop_due(Instant::now()) {
                    send_now(&*inner, &mut poller, &packet).await;
                }
            }
        }
    }
}

async fn send_now(inner: &dyn AsyncUdpSocket, poller: &mut Pin<Box<dyn UdpPoller>>, p: &Outgoing) {
    let transmit = Transmit {
        destination: p.destination,
        ecn: p.ecn,
        contents: &p.contents,
        segment_size: None,
        src_ip: p.src_ip,
    };
    loop {
        match inner.try_send(&transmit) {
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                if std::future::poll_fn(|cx| poller.as_mut().poll_writable(cx))
                    .await
                    .is_err()
                {
                    return;
                }
            }
            // Sent, or an error a router would not report either.
            _ => return,
        }
    }
}

/// Reads the real socket, passes each datagram through the down link, and releases it to the
/// inbox when its time comes.
async fn recv_task(inner: Arc<dyn AsyncUdpSocket>, mut link: Link, inbox: Arc<Mutex<Inbox>>) {
    let mut buf = vec![0u8; RECV_BUFFER];
    let mut line: DelayLine<Incoming> = DelayLine::new();
    loop {
        let next = line.next_at();
        tokio::select! {
            got = std::future::poll_fn(|cx| {
                let mut meta = [RecvMeta::default()];
                let mut bufs = [IoSliceMut::new(&mut buf)];
                match inner.poll_recv(cx, &mut bufs, &mut meta) {
                    Poll::Ready(Ok(n)) => Poll::Ready(Ok((n, meta[0]))),
                    Poll::Ready(Err(e)) => Poll::Ready(Err(e)),
                    Poll::Pending => Poll::Pending,
                }
            }) => {
                let (n, meta) = match got {
                    Ok(got) => got,
                    // Windows reports an ICMP "port unreachable" as an error of the next
                    // receive; quinn ignores those too.
                    Err(_) => continue,
                };
                if n == 0 || line.heap.len() >= LINE_CAPACITY {
                    continue;
                }
                let stride = if meta.stride == 0 { meta.len } else { meta.stride };
                for datagram in buf[..meta.len].chunks(stride.max(1)) {
                    if let Verdict::Deliver(at) = link.admit_now(datagram.len()) {
                        line.push(at, Incoming {
                            addr: meta.addr,
                            ecn: meta.ecn,
                            dst_ip: meta.dst_ip,
                            contents: datagram.to_vec(),
                        });
                    }
                }
            }
            () = sleep_until(next) => {
                let mut released = Vec::new();
                while let Some(packet) = line.pop_due(Instant::now()) {
                    released.push(packet);
                }
                let mut inbox = inbox.lock_any();
                for packet in released {
                    if inbox.packets.len() < INBOX_CAPACITY {
                        inbox.packets.push_back(packet);
                    }
                }
                if !inbox.packets.is_empty()
                    && let Some(waker) = inbox.waker.take()
                {
                    waker.wake();
                }
            }
        }
    }
}

/// `try_send` never blocks (a full router queue drops instead), so the socket is always
/// writable.
#[derive(Debug)]
struct AlwaysWritable;

impl UdpPoller for AlwaysWritable {
    fn poll_writable(self: Pin<&mut Self>, _cx: &mut Context) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }
}

impl AsyncUdpSocket for ShapedSocket {
    fn create_io_poller(self: Arc<Self>) -> Pin<Box<dyn UdpPoller>> {
        Box::pin(AlwaysWritable)
    }

    fn try_send(&self, transmit: &Transmit) -> io::Result<()> {
        // `max_transmit_segments` is 1, but split a batch anyway so each packet is shaped.
        let size = transmit
            .segment_size
            .unwrap_or(transmit.contents.len())
            .max(1);
        let mut up = self.up.lock_any();
        for datagram in transmit.contents.chunks(size) {
            if let Verdict::Deliver(at) = up.admit_now(datagram.len()) {
                // A full delay line drops, like a router.
                let _ = self.outgoing.try_send((
                    at,
                    Outgoing {
                        destination: transmit.destination,
                        ecn: transmit.ecn,
                        src_ip: transmit.src_ip,
                        contents: datagram.to_vec(),
                    },
                ));
            }
        }
        Ok(())
    }

    fn poll_recv(
        &self,
        cx: &mut Context,
        bufs: &mut [IoSliceMut<'_>],
        meta: &mut [RecvMeta],
    ) -> Poll<io::Result<usize>> {
        let mut inbox = self.inbox.lock_any();
        if inbox.packets.is_empty() {
            match &inbox.waker {
                Some(waker) if waker.will_wake(cx.waker()) => {}
                _ => inbox.waker = Some(cx.waker().clone()),
            }
            return Poll::Pending;
        }
        let mut count = 0;
        for (buf, meta) in bufs.iter_mut().zip(meta.iter_mut()) {
            let Some(packet) = inbox.packets.pop_front() else {
                break;
            };
            let len = packet.contents.len().min(buf.len());
            buf[..len].copy_from_slice(&packet.contents[..len]);
            *meta = RecvMeta {
                addr: packet.addr,
                len,
                stride: len,
                ecn: packet.ecn,
                dst_ip: packet.dst_ip,
            };
            count += 1;
        }
        Poll::Ready(Ok(count))
    }

    fn local_addr(&self) -> io::Result<SocketAddr> {
        self.inner.local_addr()
    }

    fn max_transmit_segments(&self) -> usize {
        1
    }

    fn max_receive_segments(&self) -> usize {
        1
    }

    fn may_fragment(&self) -> bool {
        self.inner.may_fragment()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    #[test]
    fn parses_a_full_shape() {
        let shape =
            Shape::parse("up=5mbit,down=20mbit,rtt=80,jitter=20,loss=1,queue=150ms").unwrap();
        assert_eq!(shape.up_bps, Some(5_000_000));
        assert_eq!(shape.down_bps, Some(20_000_000));
        assert_eq!(shape.rtt, ms(80));
        assert_eq!(shape.jitter, ms(20));
        assert_eq!(shape.loss_percent, 1.0);
        assert_eq!(shape.queue, ms(150));
        assert!(!shape.reorder);
        assert_eq!(
            shape.to_string(),
            "up 5 Mbit/s, down 20 Mbit/s, rtt 80 ms ±20, loss 1 %, queue 150 ms"
        );
    }

    #[test]
    fn parses_a_subset_with_defaults() {
        let shape = Shape::parse(" up = 512kbit , loss=2.5% ,reorder=1").unwrap();
        assert_eq!(shape.up_bps, Some(512_000));
        assert_eq!(shape.down_bps, None);
        assert_eq!(shape.rtt, Duration::ZERO);
        assert_eq!(shape.loss_percent, 2.5);
        assert_eq!(shape.queue, DEFAULT_QUEUE);
        assert!(shape.reorder);
        assert_eq!(
            shape.to_string(),
            "up 512 kbit/s, down unlimited, rtt 0 ms, loss 2.5 %, queue 150 ms, reorder"
        );
        assert_eq!(
            Shape::parse("down=1.5Mbit").unwrap().down_bps,
            Some(1_500_000)
        );
    }

    #[test]
    fn rejects_bad_shapes() {
        for bad in [
            "",
            ",",
            "up",
            "up=5",
            "up=fastmbit",
            "up=0mbit",
            "rtt=-5",
            "rtt=8.5",
            "jitter=abc",
            "loss=101",
            "loss=x",
            "reorder=maybe",
            "speed=5mbit",
        ] {
            assert!(Shape::parse(bad).is_err(), "{bad:?} should be refused");
        }
    }

    /// Offered faster than the rate, a link lets the rate through and drops what does not fit
    /// in its queue.
    #[test]
    fn rate_limits_and_tail_drops() {
        let shape = Shape::parse("up=8mbit,queue=150").unwrap();
        let mut link = shape.up();
        let start = Instant::now();
        // 1000 packets of 1000 bytes at once: 8 Mbit/s is 1 ms each.
        let verdicts: Vec<Verdict> = (0..1000)
            .map(|_| link.admit(start, 1000, 1.0, 0.0))
            .collect();
        let delivered: Vec<Instant> = verdicts
            .iter()
            .filter_map(|v| match v {
                Verdict::Deliver(at) => Some(*at),
                _ => None,
            })
            .collect();
        // Admitted while the backlog is at most 150 ms: 151 packets.
        assert_eq!(delivered.len(), 151);
        assert!(verdicts[151..].iter().all(|v| *v == Verdict::QueueFull));
        assert_eq!(delivered[0] - start, ms(1));
        assert_eq!(*delivered.last().unwrap() - start, ms(151));

        // Offered at 9.6 Mbit/s for 2 s: what comes out over time is 8 Mbit/s.
        let mut link = shape.up();
        let mut out = Vec::new();
        for n in 0..2000u64 {
            if let Verdict::Deliver(at) = link.admit(start + ms(n), 1200, 1.0, 0.0) {
                out.push(at);
            }
        }
        let last = *out.last().unwrap();
        let bits = out.len() as f64 * 1200.0 * 8.0;
        let rate = bits / (last - start).as_secs_f64();
        assert!((rate - 8e6).abs() < 8e4, "rate {rate}");
        assert!(out.len() < 2000, "some were dropped");
    }

    #[test]
    fn delays_half_the_rtt_with_jitter_in_order() {
        let shape = Shape::parse("rtt=80,jitter=20").unwrap();
        let mut link = shape.down();
        let start = Instant::now();
        assert_eq!(
            link.admit(start, 1200, 1.0, 0.0),
            Verdict::Deliver(start + ms(40))
        );
        assert_eq!(
            link.admit(start + ms(10), 1200, 1.0, 1.0),
            Verdict::Deliver(start + ms(60))
        );
        // Would come out at 40 ms, but stays behind the one before it.
        assert_eq!(
            link.admit(start + ms(10), 1200, 1.0, -1.0),
            Verdict::Deliver(start + ms(60))
        );
        let mut link = Shape::parse("rtt=80,jitter=20,reorder=1").unwrap().down();
        link.admit(start + ms(10), 1200, 1.0, 1.0);
        assert_eq!(
            link.admit(start + ms(10), 1200, 1.0, -1.0),
            Verdict::Deliver(start + ms(40))
        );
    }

    #[test]
    fn loses_the_given_share() {
        let mut link = Shape::parse("loss=10").unwrap().up();
        let now = Instant::now();
        assert_eq!(link.admit(now, 100, 0.05, 0.0), Verdict::Lost);
        assert_eq!(link.admit(now, 100, 0.15, 0.0), Verdict::Deliver(now));
        let lost = (0..10_000)
            .filter(|_| link.admit_now(100) == Verdict::Lost)
            .count();
        assert!((700..1300).contains(&lost), "lost {lost} of 10000");
    }

    #[test]
    fn delay_line_releases_in_time_order() {
        let start = Instant::now();
        let mut line = DelayLine::new();
        line.push(start + ms(30), "c");
        line.push(start + ms(10), "a");
        line.push(start + ms(10), "b");
        assert_eq!(line.pop_due(start), None);
        assert_eq!(line.pop_due(start + ms(10)), Some("a"));
        assert_eq!(line.pop_due(start + ms(10)), Some("b"));
        assert_eq!(line.pop_due(start + ms(20)), None);
        assert_eq!(line.next_at(), Some(start + ms(30)));
        assert_eq!(line.pop_due(start + ms(40)), Some("c"));
    }

    /// A real QUIC transfer over loopback through a shaped client socket: 2 MB at 8 Mbit/s up
    /// takes at least 2 s and arrives intact.
    #[tokio::test]
    async fn quic_transfer_is_held_to_the_rate() {
        let _ = rustls::crypto::ring::default_provider().install_default();
        let dir = std::env::temp_dir().join(format!("hermes-cc-shaper-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut config = hermes_server::config::Config::default();
        config.storage.data_dir = dir.join("data");
        std::fs::create_dir_all(&config.storage.data_dir).unwrap();
        let (server, cert_sha256) =
            hermes_server::voice::endpoint::bind(&config, "127.0.0.1:0".parse().unwrap()).unwrap();
        let server_addr = server.local_addr().unwrap();

        const SIZE: usize = 2 * 1024 * 1024;
        let data: Vec<u8> = (0..SIZE).map(|i| (i % 251) as u8).collect();
        let accept = server.clone();
        let received = tokio::spawn(async move {
            let conn = accept.accept().await.unwrap().await.unwrap();
            let mut stream = conn.accept_uni().await.unwrap();
            let got = stream.read_to_end(SIZE + 1).await.unwrap();
            (got, conn)
        });

        let shape = Shape::parse("up=8mbit").unwrap();
        let mut client = client_endpoint("127.0.0.1:0".parse().unwrap(), &shape).unwrap();
        let fingerprint = crate::address::Fingerprint::parse(&cert_sha256).unwrap();
        let crypto = crate::tls::voice_config(fingerprint).unwrap();
        let crypto = quinn::crypto::rustls::QuicClientConfig::try_from(crypto).unwrap();
        let mut client_config = quinn::ClientConfig::new(Arc::new(crypto));
        client_config.transport_config(Arc::new(super::super::transport::transport_config()));
        client.set_default_client_config(client_config);
        let conn = client
            .connect(server_addr, "hermes-voice")
            .unwrap()
            .await
            .unwrap();

        let started = std::time::Instant::now();
        let mut send = conn.open_uni().await.unwrap();
        send.write_all(&data).await.unwrap();
        send.finish().unwrap();
        let (got, server_conn) = tokio::time::timeout(Duration::from_secs(30), received)
            .await
            .expect("the transfer finishes")
            .unwrap();
        let took = started.elapsed();
        eprintln!("2 MB at 8 Mbit/s took {took:?}");
        assert!(got == data, "the data arrives intact");
        // 16.8 Mbit at 8 Mbit/s is 2.1 s.
        assert!(took >= Duration::from_millis(1800), "took {took:?}");
        assert!(took < Duration::from_secs(15), "took {took:?}");

        conn.close(0u32.into(), b"done");
        server_conn.close(0u32.into(), b"done");
        client.wait_idle().await;
        server.close(0u32.into(), b"done");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
