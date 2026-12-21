//! Wire format shared by the phone and the PC. See `protocol/v1/`.
//!
//! One frame format for both sides, defined once here and mirrored in
//! Kotlin. If the two ever disagree, the golden tests fail first.

pub const MAGIC: [u8; 4] = *b"SOT1";
pub const VERSION: u8 = 1;
pub const HEADER_LEN: usize = 20;
pub const SAMPLE_RATE: u32 = 16_000;
pub const FRAME_MS: u32 = 10;
pub const FRAME_SAMPLES: usize = (SAMPLE_RATE * FRAME_MS / 1000) as usize;
pub const FRAME_BYTES: usize = FRAME_SAMPLES * 2;
/// Hard cap on one datagram. A frame is 320 bytes; anything far above
/// that is a bug or an attack, and is rejected before it is copied.
pub const MAX_PAYLOAD: usize = 1_200;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum MessageType {
    Audio = 1,
    Ping = 2,
    Pong = 3,
}

impl MessageType {
    fn from_byte(byte: u8) -> Result<Self, Error> {
        match byte {
            1 => Ok(Self::Audio),
            2 => Ok(Self::Ping),
            3 => Ok(Self::Pong),
            other => Err(Error::UnknownType(other)),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Header {
    pub kind: MessageType,
    pub sequence: u32,
    /// Sender monotonic clock, microseconds. Only deltas are meaningful.
    pub sent_at_us: u64,
    pub payload_len: u16,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    TooShort,
    BadMagic,
    UnsupportedVersion(u8),
    UnknownType(u8),
    PayloadTooLarge(usize),
    TruncatedPayload,
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{self:?}")
    }
}

impl std::error::Error for Error {}

/// Writes `header` + `payload` into `out`, returning the total length.
/// The caller owns the buffer so the hot path never allocates.
pub fn encode(header: &Header, payload: &[u8], out: &mut [u8]) -> Result<usize, Error> {
    if payload.len() > MAX_PAYLOAD {
        return Err(Error::PayloadTooLarge(payload.len()));
    }
    let total = HEADER_LEN + payload.len();
    if out.len() < total {
        return Err(Error::TooShort);
    }
    out[0..4].copy_from_slice(&MAGIC);
    out[4] = VERSION;
    out[5] = header.kind as u8;
    out[6..10].copy_from_slice(&header.sequence.to_be_bytes());
    out[10..18].copy_from_slice(&header.sent_at_us.to_be_bytes());
    out[18..20].copy_from_slice(&(payload.len() as u16).to_be_bytes());
    out[HEADER_LEN..total].copy_from_slice(payload);
    Ok(total)
}

/// Parses a datagram without copying: the payload borrows from the
/// receive buffer, so decoding a frame costs a few integer reads.
pub fn decode(datagram: &[u8]) -> Result<(Header, &[u8]), Error> {
    if datagram.len() < HEADER_LEN {
        return Err(Error::TooShort);
    }
    if datagram[0..4] != MAGIC {
        return Err(Error::BadMagic);
    }
    if datagram[4] != VERSION {
        return Err(Error::UnsupportedVersion(datagram[4]));
    }
    let payload_len = u16::from_be_bytes([datagram[18], datagram[19]]) as usize;
    if payload_len > MAX_PAYLOAD {
        return Err(Error::PayloadTooLarge(payload_len));
    }
    if datagram.len() < HEADER_LEN + payload_len {
        return Err(Error::TruncatedPayload);
    }
    let header = Header {
        kind: MessageType::from_byte(datagram[5])?,
        sequence: u32::from_be_bytes(datagram[6..10].try_into().unwrap()),
        sent_at_us: u64::from_be_bytes(datagram[10..18].try_into().unwrap()),
        payload_len: payload_len as u16,
    };
    Ok((header, &datagram[HEADER_LEN..HEADER_LEN + payload_len]))
}

/// Control channel messages, one UTF-8 line each over TCP.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Control {
    Hello {
        pc_name: String,
        code: String,
    },
    /// Phone's immediate reply to Hello: the request was received
    /// and the comparison code is on screen (or in the approval
    /// notification). Without it the desktop cannot tell "the
    /// phone is showing the code" from "the request went into a
    /// stale mDNS record and nobody is listening", and it used to
    /// claim the request had arrived before connecting at all.
    /// `version` is the phone app's control-protocol version, so a
    /// future mismatch can say "update the phone app" plainly.
    HelloAck {
        version: u32,
    },
    Accept,
    Reject,
    Start {
        udp_port: u16,
    },
    /// Phone's reply to Start: which capture engine ran and how deep
    /// its buffers are, so the PC can estimate capture latency.
    Streaming {
        engine: String,
        sample_rate: u32,
        burst_frames: u32,
        buffer_frames: u32,
        sharing: String,
        path: String,
    },
    Stop,
    Ping {
        sent_at_us: u64,
    },
    Pong {
        sent_at_us: u64,
    },
}

impl Control {
    pub fn to_line(&self) -> String {
        match self {
            Self::Hello { pc_name, code } => format!("HELLO\t{pc_name}\t{code}\n"),
            Self::HelloAck { version } => format!("HELLO_ACK\t{version}\n"),
            Self::Accept => "ACCEPT\n".into(),
            Self::Reject => "REJECT\n".into(),
            Self::Start { udp_port } => format!("START\t{udp_port}\n"),
            Self::Streaming {
                engine,
                sample_rate,
                burst_frames,
                buffer_frames,
                sharing,
                path,
            } => format!(
                "STREAMING\t{engine}\t{sample_rate}\t{burst_frames}\t{buffer_frames}\t{sharing}\t{path}\n"
            ),
            Self::Stop => "STOP\n".into(),
            Self::Ping { sent_at_us } => format!("PING\t{sent_at_us}\n"),
            Self::Pong { sent_at_us } => format!("PONG\t{sent_at_us}\n"),
        }
    }

    pub fn parse(line: &str) -> Option<Self> {
        let mut parts = line.trim_end().split('\t');
        match parts.next()? {
            "HELLO" => Some(Self::Hello {
                pc_name: parts.next()?.to_string(),
                code: parts.next()?.to_string(),
            }),
            "HELLO_ACK" => Some(Self::HelloAck {
                version: parts.next()?.parse().ok()?,
            }),
            "ACCEPT" => Some(Self::Accept),
            "REJECT" => Some(Self::Reject),
            "START" => Some(Self::Start {
                udp_port: parts.next()?.parse().ok()?,
            }),
            "STREAMING" => Some(Self::Streaming {
                engine: parts.next()?.to_string(),
                sample_rate: parts.next()?.parse().ok()?,
                burst_frames: parts.next()?.parse().ok()?,
                buffer_frames: parts.next()?.parse().ok()?,
                sharing: parts.next()?.to_string(),
                path: parts.next()?.to_string(),
            }),
            "STOP" => Some(Self::Stop),
            "PING" => Some(Self::Ping {
                sent_at_us: parts.next()?.parse().ok()?,
            }),
            "PONG" => Some(Self::Pong {
                sent_at_us: parts.next()?.parse().ok()?,
            }),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn audio_header(sequence: u32) -> Header {
        Header {
            kind: MessageType::Audio,
            sequence,
            sent_at_us: 123_456_789,
            payload_len: FRAME_BYTES as u16,
        }
    }

    #[test]
    fn audio_frame_round_trips() {
        let payload = [7u8; FRAME_BYTES];
        let mut buf = [0u8; HEADER_LEN + FRAME_BYTES];
        let len = encode(&audio_header(42), &payload, &mut buf).unwrap();
        let (header, decoded) = decode(&buf[..len]).unwrap();
        assert_eq!(header, audio_header(42));
        assert_eq!(decoded, payload);
    }

    #[test]
    fn rejects_bad_magic_and_version() {
        let mut buf = [0u8; HEADER_LEN + FRAME_BYTES];
        let len = encode(&audio_header(1), &[0u8; FRAME_BYTES], &mut buf).unwrap();
        buf[0] = b'X';
        assert_eq!(decode(&buf[..len]), Err(Error::BadMagic));
        buf[0] = b'S';
        buf[4] = 99;
        assert_eq!(decode(&buf[..len]), Err(Error::UnsupportedVersion(99)));
    }

    #[test]
    fn rejects_oversized_and_truncated() {
        let mut buf = vec![0u8; HEADER_LEN + MAX_PAYLOAD + 1];
        assert!(matches!(
            encode(&audio_header(1), &vec![0u8; MAX_PAYLOAD + 1], &mut buf),
            Err(Error::PayloadTooLarge(_))
        ));
        let len = encode(&audio_header(1), &[0u8; FRAME_BYTES], &mut buf).unwrap();
        assert_eq!(decode(&buf[..len - 1]), Err(Error::TruncatedPayload));
    }

    #[test]
    fn control_lines_round_trip() {
        let messages = [
            Control::Hello {
                pc_name: "Soliman PC".into(),
                code: "482913".into(),
            },
            Control::HelloAck { version: 2 },
            Control::Accept,
            Control::Start { udp_port: 47_111 },
            Control::Streaming {
                engine: "aaudio".into(),
                sample_rate: 48_000,
                burst_frames: 192,
                buffer_frames: 384,
                sharing: "exclusive".into(),
                path: "mmap".into(),
            },
            Control::Stop,
            Control::Ping { sent_at_us: 99 },
        ];
        for message in messages {
            assert_eq!(Control::parse(&message.to_line()), Some(message));
        }
        assert_eq!(Control::parse("NOPE\n"), None);
    }
}
