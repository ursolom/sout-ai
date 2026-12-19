# Architecture

SŌT is a modular monolith: one Windows binary, one Android companion,
and a small set of Rust crates with hard boundaries.

## Boundaries

| Unit | Owns | Must not |
|---|---|---|
| `sout-core` | Domain types, state machine, use cases, ports | Slint, Win32, sockets, ONNX |
| `sout-protocol` | Frame codec, message ids, versions, validation | Product meaning, running services |
| `sout-network` | mDNS, pairing, secure sessions, reconnect | ASR, recording, UI, text |
| `sout-audio` | PCM contract, sequence checks, bounded buffers | Model loading, transcription |
| `sout-speech` | VAD, ASR backend, decoder, text cleanup | Network, UI, injection, secrets |
| `sout-windows-platform` | Tray, hotkey, SendInput, DPAPI, DWM | Product rules, transcript logic |
| `sout-storage` | Settings, migrations, repositories | Raw audio, transcript history |
| `sout-ui` | Screens, components, UI bridge | Business rules, network, file I/O |
| `apps/desktop-windows` | Composition root, wiring, shutdown | Business logic |
| `apps/android` | Mic capture, advertising, Allow screen | ASR, text cleanup |

## Rules

1. `sout-core` is the single source of truth for connection and
   dictation state. Adapters depend on its ports, never the reverse.
2. No circular dependencies between crates.
3. Every channel and buffer is bounded, with a stated overflow policy.
4. ASR runs on a dedicated worker, never on the UI or network threads.
5. Audio latency is a budget, not a hope: p50 ≤ 40 ms and p95 ≤ 80 ms
   from phone capture to PC buffer, measured on real devices. Audio
   travels over UDP; control and pairing over TCP/TLS.
6. A new crate needs an ADR explaining why the split pays for itself.

The full specification is the source of truth for product behavior;
this file only fixes module ownership.
