# Protocol v1

Two channels between phone and PC on the same LAN:

- **Control (TCP):** discovery follow-up, Allow pairing, start/stop,
  ping. Reliability matters here, latency does not.
- **Audio (UDP):** 10 ms PCM frames. A lost frame is concealed, never
  retransmitted, so it cannot stall the frames behind it.

## Discovery

The phone advertises `_sout._tcp` over mDNS with its device name and
control port. The PC browses, lists names, and connects to the chosen
phone. Manual LAN IP/port entry is the fallback when a router blocks
multicast.

## Control messages

One UTF-8 line per message, tab-separated:

| Message | Direction | Meaning |
|---|---|---|
| `HELLO\t<pc-name>\t<code>` | PC → phone | Pairing request, code shown on both screens |
| `ACCEPT` / `REJECT` | phone → PC | User decision on the Allow prompt |
| `START\t<udp-port>` | PC → phone | Begin streaming audio to this UDP port |
| `STOP` | PC → phone | Stop capture immediately |
| `PING\t<sent-at-us>` / `PONG\t<sent-at-us>` | both | Round-trip measurement |

The comparison code in this slice is display-only. Secure pairing with
a reviewed protocol and channel binding lands before release; see the
threat model work in the pairing phase.

## Audio datagrams

20-byte header, network byte order, then PCM16 little-endian mono at
16 kHz (320 bytes per 10 ms frame):

| Field | Size | Notes |
|---|---:|---|
| magic | 4 | `SOT1` |
| version | 1 | `1` |
| type | 1 | `1` = audio, `2` = ping, `3` = pong |
| sequence | 4 | Per-session, starts anywhere, increments by 1 |
| sent-at | 8 | Sender monotonic microseconds; only deltas matter |
| payload length | 2 | Max 1200; larger datagrams are rejected |

The phone sends every frame twice. Duplicates are dropped by sequence
number on the PC. This trades trivial LAN bandwidth for hiding single
packet loss without retransmission delay.

## Latency budget

p50 ≤ 40 ms, p95 ≤ 80 ms from phone capture to PC buffer, measured on
real devices: capture burst, 10 ms framing, Wi-Fi transit, and a
dedicated Rust receive thread with preallocated buffers and no
allocations in the loop.
