//! Discovery, control channel, and the UDP audio receiver.
//!
//! Audio rides UDP in 10 ms frames: a lost frame is concealed, never
//! retransmitted, so it can never stall the frames behind it. Control
//! and pairing ride TCP, where reliability matters and latency does not.

use std::io::{BufRead, BufReader, Write};
use std::net::{IpAddr, SocketAddr, TcpStream, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use mdns_sd::{ServiceDaemon, ServiceEvent};
use sout_audio::{FrameRing, LinkStats, StatsTracker};
use sout_protocol::{decode, Control, MessageType, FRAME_BYTES, HEADER_LEN};

pub const SERVICE_TYPE: &str = "_sout._tcp.local.";

#[derive(Debug, Clone)]
pub struct DiscoveredPhone {
    pub name: String,
    pub address: SocketAddr,
}

/// Browses mDNS for `wait` and returns phones by their advertised name.
pub fn discover(wait: Duration) -> std::io::Result<Vec<DiscoveredPhone>> {
    let daemon = ServiceDaemon::new().map_err(std::io::Error::other)?;
    let receiver = daemon.browse(SERVICE_TYPE).map_err(std::io::Error::other)?;
    let deadline = Instant::now() + wait;
    let mut phones: Vec<DiscoveredPhone> = Vec::new();
    while Instant::now() < deadline {
        let remaining = deadline - Instant::now();
        match receiver.recv_timeout(remaining) {
            Ok(ServiceEvent::ServiceResolved(info)) => {
                let name = info
                    .get_fullname()
                    .split('.')
                    .next()
                    .unwrap_or("phone")
                    .to_string();
                if let Some(ip) = choose_address(info.get_addresses()) {
                    let address = SocketAddr::new(ip, info.get_port());
                    // mDNS re-announces the same phone repeatedly;
                    // the list shows each address once.
                    if !phones.iter().any(|p| p.address == address) {
                        phones.push(DiscoveredPhone { name, address });
                    }
                }
            }
            Ok(_) => {}
            Err(_) => break,
        }
    }
    let _ = daemon.shutdown();
    Ok(phones)
}

/// Picks the address the desktop should actually dial.
///
/// A phone advertises every interface it has, and the set order
/// is arbitrary: taking the first address could hand the desktop
/// an IPv6 link-local address with no scope, or a VPN interface,
/// while the reachable Wi-Fi IPv4 sat in the same record. That
/// failure looked exactly like "the code never appeared on the
/// phone": discovery worked, TCP connect timed out, and Hello
/// never arrived. Prefer private IPv4, then any IPv4, then
/// global IPv6; link-local IPv6 is a last resort.
fn choose_address(addresses: &std::collections::HashSet<IpAddr>) -> Option<IpAddr> {
    fn rank(ip: &IpAddr) -> u8 {
        match ip {
            IpAddr::V4(v4) if v4.is_private() => 0,
            IpAddr::V4(v4) if !v4.is_loopback() && !v4.is_link_local() => 1,
            IpAddr::V6(v6) if !v6.is_loopback() && (v6.segments()[0] & 0xffc0) != 0xfe80 => 2,
            IpAddr::V4(_) => 3,
            IpAddr::V6(_) => 4,
        }
    }
    addresses.iter().copied().min_by_key(rank)
}

pub struct ControlChannel {
    reader: BufReader<TcpStream>,
    writer: TcpStream,
}

impl ControlChannel {
    pub fn connect(address: SocketAddr) -> std::io::Result<Self> {
        let stream = TcpStream::connect_timeout(&address, Duration::from_secs(5))?;
        // Control messages are tiny and time-sensitive (Allow, Start,
        // Stop). Nagle would hold them back to batch with later bytes.
        stream.set_nodelay(true)?;
        Ok(Self {
            reader: BufReader::new(stream.try_clone()?),
            writer: stream,
        })
    }

    pub fn send(&mut self, message: &Control) -> std::io::Result<()> {
        self.writer.write_all(message.to_line().as_bytes())
    }

    /// A second handle on the same socket, for cancelling a wait.
    ///
    /// Pairing blocks in `receive` while a human decides on the
    /// phone. The UI's Cancel button needs a way to end that wait
    /// from another thread: shutting this handle down makes the
    /// blocked read return at once, and the session thread can
    /// tell a user cancel apart from a network failure by checking
    /// its own flag. Nothing else should write through this handle.
    pub fn shutdown_handle(&self) -> std::io::Result<TcpStream> {
        self.writer.try_clone()
    }

    /// Bounds how long `receive` waits. Used for the optional
    /// STREAMING report so an older phone build cannot hang Start.
    pub fn set_read_timeout(&self, timeout: Option<Duration>) -> std::io::Result<()> {
        self.writer.set_read_timeout(timeout)
    }

    pub fn receive(&mut self) -> std::io::Result<Option<Control>> {
        let mut line = String::new();
        if self.reader.read_line(&mut line)? == 0 {
            return Ok(None);
        }
        Ok(Control::parse(&line))
    }

    /// Round-trip time to the phone; half of it approximates one-way
    /// network latency on a quiet LAN.
    pub fn ping_rtt(&mut self, sent_at_us: u64) -> std::io::Result<Duration> {
        let start = Instant::now();
        self.send(&Control::Ping { sent_at_us })?;
        loop {
            match self.receive()? {
                Some(Control::Pong { .. }) => return Ok(start.elapsed()),
                Some(_) => continue,
                None => {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::UnexpectedEof,
                        "phone closed control channel",
                    ))
                }
            }
        }
    }
}

/// Why a pairing attempt ended, in stages the UI can word
/// honestly. The old flow waited a full minute and then guessed;
/// each stage here fails at its own deadline with its own cause.
#[derive(Debug)]
pub enum PairError {
    /// TCP connected and Hello was sent, but the phone never
    /// acknowledged showing the code. An older phone app (before
    /// HELLO_ACK) looks exactly like this, and so does a control
    /// server wedged on a half-open connection.
    NoAck,
    /// The phone acknowledged, then the human said no.
    Rejected,
    /// The phone acknowledged, then nobody answered in time.
    ApprovalTimeout,
    /// The channel broke mid-handshake.
    Io(std::io::Error),
}

/// Runs the Hello handshake: send Hello, wait for the phone to
/// acknowledge it is showing the code, then wait for the human.
///
/// `on_ack` fires the moment the acknowledgement lands, which is
/// the first moment the UI may say the request reached the phone.
/// Deadlines are parameters so tests run in milliseconds while
/// production waits seconds for the ack and a minute for Allow.
/// Receives one control line, giving up after `wait`.
///
/// The deadline is enforced by a timer thread that shuts the
/// socket down, not by SO_RCVTIMEO: Windows spells a receive
/// timeout several ways across versions, and pairing must fail
/// as a named stage (NoAck / ApprovalTimeout), never as a
/// generic I/O error or a hang. Shutting down only happens
/// once the deadline has passed, when pairing is over anyway;
/// a reply that lands in time cancels the timer.
enum ReceiveError {
    Deadline,
    Io(std::io::Error),
}

fn receive_deadline(
    control: &mut ControlChannel,
    wait: Duration,
) -> Result<Option<Control>, ReceiveError> {
    let cancelled = Arc::new(AtomicBool::new(false));
    let fired = Arc::new(AtomicBool::new(false));
    if let Ok(handle) = control.shutdown_handle() {
        let cancelled = Arc::clone(&cancelled);
        let fired = Arc::clone(&fired);
        std::thread::spawn(move || {
            std::thread::sleep(wait);
            if !cancelled.load(Ordering::Relaxed) {
                fired.store(true, Ordering::Relaxed);
                let _ = handle.shutdown(std::net::Shutdown::Both);
            }
        });
    }
    let result = control.receive();
    cancelled.store(true, Ordering::Relaxed);
    match result {
        Ok(Some(message)) => Ok(Some(message)),
        _ if fired.load(Ordering::Relaxed) => Err(ReceiveError::Deadline),
        Ok(None) => Ok(None),
        Err(error) => Err(ReceiveError::Io(error)),
    }
}

pub fn pair(
    control: &mut ControlChannel,
    pc_name: &str,
    code: &str,
    ack_wait: Duration,
    approval_wait: Duration,
    on_ack: impl FnOnce(),
) -> Result<(), PairError> {
    control
        .send(&Control::Hello {
            pc_name: pc_name.to_string(),
            code: code.to_string(),
        })
        .map_err(PairError::Io)?;
    match receive_deadline(control, ack_wait) {
        Ok(Some(Control::HelloAck { .. })) => on_ack(),
        // An old phone app answers only after Allow, so Accept or
        // Reject as the first word means the code was shown and
        // decided without an ack. Honor the decision; the version
        // gap is reported by the caller when it matters.
        Ok(Some(Control::Accept)) => return Ok(()),
        Ok(Some(Control::Reject)) => return Err(PairError::Rejected),
        Err(ReceiveError::Deadline) | Ok(_) => return Err(PairError::NoAck),
        Err(ReceiveError::Io(error)) => return Err(PairError::Io(error)),
    }
    match receive_deadline(control, approval_wait) {
        Ok(Some(Control::Accept)) => Ok(()),
        Ok(Some(Control::Reject)) => Err(PairError::Rejected),
        Err(ReceiveError::Deadline) => Err(PairError::ApprovalTimeout),
        Ok(_) => Err(PairError::Io(std::io::Error::new(
            std::io::ErrorKind::UnexpectedEof,
            "phone closed control channel during pairing",
        ))),
        Err(ReceiveError::Io(error)) => Err(PairError::Io(error)),
    }
}

pub struct AudioReceiver {
    socket: UdpSocket,
    pub ring: FrameRing,
    tracker: StatsTracker,
    started: Instant,
}

impl AudioReceiver {
    pub fn bind() -> std::io::Result<Self> {
        let socket = UdpSocket::bind("0.0.0.0:0")?;
        // Short timeout so the receive loop can notice the stop flag
        // promptly without a second thread closing the socket.
        socket.set_read_timeout(Some(Duration::from_millis(200)))?;
        Ok(Self {
            socket,
            ring: FrameRing::new(),
            tracker: StatsTracker::new(),
            started: Instant::now(),
        })
    }

    pub fn port(&self) -> u16 {
        self.socket.local_addr().map(|a| a.port()).unwrap_or(0)
    }

    /// Receives until `stop` is set. Buffers are allocated once here;
    /// the loop itself performs no allocation.
    pub fn run(&mut self, stop: &AtomicBool, on_frame: impl FnMut(&[u8])) {
        self.run_observed(stop, Duration::MAX, on_frame, |_| {});
    }

    /// Same receive loop, plus a stats snapshot every `interval`.
    ///
    /// The snapshot is how the UI shows live jitter/loss without
    /// touching the hot path: the loop already wakes on its socket
    /// timeout, and reporting a copied struct a few times per second
    /// costs nothing next to 100 frames per second.
    pub fn run_observed(
        &mut self,
        stop: &AtomicBool,
        interval: Duration,
        mut on_frame: impl FnMut(&[u8]),
        mut on_stats: impl FnMut(LinkStats),
    ) {
        let mut datagram = [0u8; HEADER_LEN + FRAME_BYTES + 64];
        let mut last_report = Instant::now();
        while !stop.load(Ordering::Relaxed) {
            match self.socket.recv(&mut datagram) {
                Ok(len) => {
                    let arrival_us = self.started.elapsed().as_micros() as u64;
                    if let Ok((header, payload)) = decode(&datagram[..len]) {
                        if header.kind == MessageType::Audio
                            && payload.len() == FRAME_BYTES
                            && self
                                .tracker
                                .observe(header.sequence, header.sent_at_us, arrival_us)
                        {
                            self.ring.push(payload);
                            on_frame(payload);
                        }
                    }
                }
                Err(ref e)
                    if e.kind() == std::io::ErrorKind::WouldBlock
                        || e.kind() == std::io::ErrorKind::TimedOut
                        // Windows reports ICMP port-unreachable on a
                        // UDP socket as ConnectionReset; the stream
                        // is not over, one datagram just had nowhere
                        // to land. Keep receiving.
                        || e.kind() == std::io::ErrorKind::ConnectionReset => {}
                Err(_) => break,
            }
            if last_report.elapsed() >= interval {
                last_report = Instant::now();
                on_stats(self.tracker.stats());
            }
        }
        // One final snapshot so the UI ends on true totals.
        if interval != Duration::MAX {
            on_stats(self.tracker.stats());
        }
    }

    pub fn stats(&self) -> LinkStats {
        self.tracker.stats()
    }

    pub fn loss_percent(&self) -> f64 {
        self.tracker.loss_percent()
    }
}

pub fn parse_manual_address(text: &str) -> Option<SocketAddr> {
    let (host, port) = text.rsplit_once(':')?;
    let ip: IpAddr = host.parse().ok()?;
    // Manual entry is a LAN fallback, never a route to the internet.
    let is_local = match ip {
        IpAddr::V4(v4) => v4.is_private() || v4.is_link_local() || v4.is_loopback(),
        IpAddr::V6(v6) => v6.is_loopback() || (v6.segments()[0] & 0xfe00) == 0xfc00,
    };
    if !is_local {
        return None;
    }
    Some(SocketAddr::new(ip, port.parse().ok()?))
}

pub fn shared_stop_flag() -> Arc<AtomicBool> {
    Arc::new(AtomicBool::new(false))
}

#[cfg(test)]
mod tests {
    use super::*;
    use sout_protocol::{encode, Header};

    #[test]
    fn manual_address_accepts_lan_only() {
        assert!(parse_manual_address("192.168.1.20:47111").is_some());
        assert!(parse_manual_address("8.8.8.8:47111").is_none());
        assert!(parse_manual_address("example.com:47111").is_none());
    }

    #[test]
    fn udp_loopback_delivers_frames_and_dedupes() {
        let mut receiver = AudioReceiver::bind().unwrap();
        let port = receiver.port();
        let stop = shared_stop_flag();
        let stop_sender = stop.clone();
        let sender = std::thread::spawn(move || {
            let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
            let mut buf = [0u8; HEADER_LEN + FRAME_BYTES];
            let mut permitted = true;
            for sequence in 0..50u32 {
                let header = Header {
                    kind: MessageType::Audio,
                    sequence,
                    sent_at_us: u64::from(sequence) * 10_000,
                    payload_len: FRAME_BYTES as u16,
                };
                let len = encode(&header, &[3u8; FRAME_BYTES], &mut buf).unwrap();
                // Phone sends each frame twice; receiver must dedupe.
                if socket.send_to(&buf[..len], ("127.0.0.1", port)).is_err()
                    || socket.send_to(&buf[..len], ("127.0.0.1", port)).is_err()
                {
                    permitted = false;
                    break;
                }
                // Pace like the phone (one frame every 10 ms, here
                // compressed): blasting all 100 datagrams at once
                // overflows the small default Windows receive
                // buffer and drops frames the receiver never saw,
                // which is a test artifact, not a receiver bug.
                std::thread::sleep(Duration::from_millis(2));
            }
            std::thread::sleep(Duration::from_millis(300));
            stop_sender.store(true, Ordering::Relaxed);
            permitted
        });
        let mut frames = 0u64;
        receiver.run(&stop, |_| frames += 1);
        if !sender.join().unwrap() {
            // Sandboxed CI may forbid UDP entirely; nothing to assert.
            return;
        }
        assert_eq!(frames, 50);
        assert_eq!(receiver.stats().duplicates, 50);
        assert_eq!(receiver.stats().lost, 0);
    }
    // A fake phone on loopback TCP: reads Hello, then answers
    // with the scripted lines. This is the pairing contract the
    // Android app implements, exercised end to end.
    fn fake_phone(script: Vec<&'static str>) -> SocketAddr {
        use std::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut writer = stream;
            let mut line = String::new();
            let _ = reader.read_line(&mut line);
            assert!(line.starts_with("HELLO\t"), "phone got: {line}");
            for reply in script {
                if writer.write_all(reply.as_bytes()).is_err() {
                    break;
                }
            }
            // Hold the socket open well past every pairing
            // deadline (2 s): if this thread closed first, a
            // timeout scenario would read EOF instead of timing
            // out, which is exactly how these tests failed on a
            // loaded Windows runner. The thread is detached; the
            // test process exits without waiting for it.
            std::thread::sleep(Duration::from_secs(15));
        });
        address
    }

    fn pair_with(script: Vec<&'static str>) -> Result<bool, PairError> {
        // Pairing scenarios run one at a time: five fake phones
        // racing on a loaded Windows runner made deadlines fire
        // for scheduling reasons, not pairing ones. The contract
        // under test is per-connection, so serializing loses
        // nothing and keeps the deadlines honest.
        static PAIR_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _guard = PAIR_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let address = fake_phone(script);
        let mut control = ControlChannel::connect(address).unwrap();
        let acked = std::cell::Cell::new(false);
        pair(
            &mut control,
            "Test PC",
            "656500",
            // Generous deadlines: a loaded Windows runner can
            // take longer than 300 ms just to schedule the fake
            // phone thread, which is not the failure under test.
            Duration::from_secs(2),
            Duration::from_secs(2),
            || acked.set(true),
        )
        .map(|()| acked.get())
    }

    #[test]
    fn pairing_acks_then_accepts() {
        assert!(matches!(
            pair_with(vec!["HELLO_ACK\t2\n", "ACCEPT\n"]),
            Ok(true)
        ));
    }

    #[test]
    fn pairing_without_ack_is_named_not_silent() {
        // The old phone app: Hello goes in, nothing comes back
        // until a human decides. That must fail fast as NoAck,
        // never as a minute of false "request delivered".
        assert!(matches!(pair_with(vec![]), Err(PairError::NoAck)));
    }

    #[test]
    fn pairing_reject_is_distinct() {
        assert!(matches!(
            pair_with(vec!["HELLO_ACK\t2\n", "REJECT\n"]),
            Err(PairError::Rejected)
        ));
    }

    #[test]
    fn pairing_approval_timeout_is_distinct() {
        assert!(matches!(
            pair_with(vec!["HELLO_ACK\t2\n"]),
            Err(PairError::ApprovalTimeout),
        ));
    }

    #[test]
    fn old_phone_accept_without_ack_still_pairs() {
        assert!(matches!(pair_with(vec!["ACCEPT\n"]), Ok(false)));
    }

    #[test]
    fn wedged_phone_fails_fast_then_retry_pairs() {
        // The intermittent failure on the target phone: the
        // control server was wedged, Hello vanished, and only a
        // force-stop revived it. The contract now: the wedged
        // attempt fails fast and named, and a fresh attempt
        // against a healthy phone pairs normally.
        assert!(matches!(pair_with(vec![]), Err(PairError::NoAck)));
        assert!(matches!(
            pair_with(vec!["HELLO_ACK\t2\n", "ACCEPT\n"]),
            Ok(true)
        ));
    }

    #[test]
    fn discovery_prefers_reachable_ipv4_over_link_local_ipv6() {
        // The pairing failure on the target phone: the record
        // carried several addresses and the desktop dialed an
        // unreachable one, so Hello never reached the phone.
        let addresses: std::collections::HashSet<IpAddr> = [
            "fe80::1".parse().unwrap(),
            "192.168.1.20".parse().unwrap(),
            "fd00::2".parse().unwrap(),
        ]
        .into_iter()
        .collect();
        assert_eq!(
            choose_address(&addresses),
            Some("192.168.1.20".parse().unwrap())
        );
        let only_v6: std::collections::HashSet<IpAddr> =
            ["fe80::1".parse().unwrap()].into_iter().collect();
        assert_eq!(choose_address(&only_v6), Some("fe80::1".parse().unwrap()));
        assert_eq!(choose_address(&Default::default()), None);
    }
}
