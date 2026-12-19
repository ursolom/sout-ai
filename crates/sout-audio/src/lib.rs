//! Bounded audio ingest and link statistics. No allocation after setup.

use sout_protocol::{FRAME_BYTES, FRAME_MS};

const RING_FRAMES: usize = 200; // 2 s of audio, hard bound.

/// Fixed-capacity ring of PCM frames. Overflow drops the oldest frame:
/// stale audio is worthless for dictation, fresh audio is not.
pub struct FrameRing {
    frames: Box<[[u8; FRAME_BYTES]; RING_FRAMES]>,
    head: usize,
    len: usize,
    pub dropped: u64,
}

impl Default for FrameRing {
    fn default() -> Self {
        Self::new()
    }
}

impl FrameRing {
    pub fn new() -> Self {
        Self {
            frames: vec![[0u8; FRAME_BYTES]; RING_FRAMES]
                .into_boxed_slice()
                .try_into()
                .unwrap(),
            head: 0,
            len: 0,
            dropped: 0,
        }
    }

    /// Copies one frame in. Wrong-sized frames are ignored rather than
    /// truncated: a partial frame would corrupt every sample after it.
    pub fn push(&mut self, frame: &[u8]) {
        if frame.len() != FRAME_BYTES {
            return;
        }
        let tail = (self.head + self.len) % RING_FRAMES;
        self.frames[tail].copy_from_slice(frame);
        if self.len == RING_FRAMES {
            self.head = (self.head + 1) % RING_FRAMES;
            self.dropped += 1;
        } else {
            self.len += 1;
        }
    }

    pub fn pop(&mut self) -> Option<[u8; FRAME_BYTES]> {
        if self.len == 0 {
            return None;
        }
        let frame = self.frames[self.head];
        self.head = (self.head + 1) % RING_FRAMES;
        self.len -= 1;
        Some(frame)
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }
}

#[derive(Debug, Default, Clone, Copy)]
pub struct LinkStats {
    pub received: u64,
    pub duplicates: u64,
    pub lost: u64,
    /// Mean absolute deviation of inter-arrival time, microseconds.
    pub jitter_us: f64,
    /// Last frame's transit estimate from the sender clock offset, if known.
    pub last_transit_us: Option<i64>,
}

pub struct StatsTracker {
    next_sequence: Option<u32>,
    last_arrival_us: Option<u64>,
    last_sent_us: Option<u64>,
    stats: LinkStats,
}

impl Default for StatsTracker {
    fn default() -> Self {
        Self::new()
    }
}

impl StatsTracker {
    pub fn new() -> Self {
        Self {
            next_sequence: None,
            last_arrival_us: None,
            last_sent_us: None,
            stats: LinkStats::default(),
        }
    }

    /// Records one frame. Returns false for duplicates (the phone sends
    /// each frame twice on purpose; the copy must not enter the ring).
    pub fn observe(&mut self, sequence: u32, sent_at_us: u64, arrival_us: u64) -> bool {
        if let Some(next) = self.next_sequence {
            if sequence < next {
                self.stats.duplicates += 1;
                return false;
            }
            self.stats.lost += u64::from(sequence - next);
        }
        self.next_sequence = Some(sequence + 1);
        self.stats.received += 1;

        if let (Some(prev_arrival), Some(prev_sent)) = (self.last_arrival_us, self.last_sent_us) {
            let arrival_gap = arrival_us.saturating_sub(prev_arrival) as f64;
            let sent_gap = sent_at_us.saturating_sub(prev_sent) as f64;
            let deviation = (arrival_gap - sent_gap).abs();
            // RFC 3550 style smoothing keeps the number stable to read.
            self.stats.jitter_us += (deviation - self.stats.jitter_us) / 16.0;
        }
        self.last_arrival_us = Some(arrival_us);
        self.last_sent_us = Some(sent_at_us);
        true
    }

    pub fn stats(&self) -> LinkStats {
        self.stats
    }

    pub fn loss_percent(&self) -> f64 {
        let total = self.stats.received + self.stats.lost;
        if total == 0 {
            0.0
        } else {
            self.stats.lost as f64 * 100.0 / total as f64
        }
    }
}

/// Minimal 16 kHz mono PCM16 WAV writer for link testing only.
pub fn wav_bytes(pcm: &[u8]) -> Vec<u8> {
    let data_len = pcm.len() as u32;
    let mut out = Vec::with_capacity(44 + pcm.len());
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data_len).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes()); // PCM
    out.extend_from_slice(&1u16.to_le_bytes()); // mono
    out.extend_from_slice(&sout_protocol::SAMPLE_RATE.to_le_bytes());
    out.extend_from_slice(&(sout_protocol::SAMPLE_RATE * 2).to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_len.to_le_bytes());
    out.extend_from_slice(pcm);
    out
}

pub const FRAME_DURATION_MS: u32 = FRAME_MS;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ring_drops_oldest_when_full() {
        let mut ring = FrameRing::new();
        for i in 0..(RING_FRAMES + 5) {
            ring.push(&[i as u8; FRAME_BYTES]);
        }
        assert_eq!(ring.len(), RING_FRAMES);
        assert_eq!(ring.dropped, 5);
        assert_eq!(ring.pop().unwrap()[0], 5);
    }

    #[test]
    fn stats_count_loss_and_duplicates() {
        let mut tracker = StatsTracker::new();
        assert!(tracker.observe(10, 0, 0));
        assert!(tracker.observe(11, 10_000, 10_100));
        assert!(!tracker.observe(11, 10_000, 10_200)); // duplicate copy
        assert!(tracker.observe(14, 40_000, 40_300)); // 12, 13 lost
        let stats = tracker.stats();
        assert_eq!(stats.received, 3);
        assert_eq!(stats.duplicates, 1);
        assert_eq!(stats.lost, 2);
        assert!(stats.jitter_us > 0.0);
    }

    #[test]
    fn wav_header_is_well_formed() {
        let wav = wav_bytes(&[0u8; FRAME_BYTES]);
        assert_eq!(&wav[0..4], b"RIFF");
        assert_eq!(&wav[36..40], b"data");
        assert_eq!(wav.len(), 44 + FRAME_BYTES);
    }
}
