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
                if let Some(ip) = info.get_addresses().iter().next() {
                    let address = SocketAddr::new(*ip, info.get_port());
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
                        || e.kind() == std::io::ErrorKind::TimedOut => {}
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
}
