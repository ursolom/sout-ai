# SŌT

Offline Egyptian Arabic dictation for Windows, with an Android phone as a
wireless microphone over the local network.

Speak Egyptian Arabic into your phone. Your PC transcribes it locally and
types it where your cursor is. No cloud, no account, no PC microphone.

## Principles

- **Fast** — audio reaches the PC in a fraction of a second; Rust owns the
  hot path on both ends.
- **Light** — small installer, small APK, low idle memory.
- **Private** — LAN only, audio stays in memory, nothing is uploaded.
- **Calm** — liquid glass where it floats, readable surfaces everywhere else.

## Layout

| Path | What lives there |
|---|---|
| `apps/desktop-windows` | Windows binary, composition root only |
| `apps/android` | Kotlin companion app (microphone) |
| `crates/sout-core` | Domain, state machine, ports. No platform code |
| `crates/sout-protocol` | Versioned wire protocol and framing |
| `crates/sout-network` | Discovery, pairing, secure transport |
| `crates/sout-audio` | PCM ingest, bounded buffers, metering |
| `crates/sout-speech` | VAD, ASR engine, text cleanup |
| `crates/sout-windows-platform` | Win32: tray, hotkey, injection, DPAPI |
| `crates/sout-storage` | Settings and repositories |
| `crates/sout-ui` | Slint UI and its typed bridge |

Crates are added as their phase starts; empty folders are not committed.

## Status

Fast phone-to-PC audio link working on real hardware: mDNS discovery,
Allow pairing, AAudio capture, 10 ms UDP frames, zero loss measured.
Desktop window (Slint) for discovery, pairing, and live link stats.

## Run

```powershell
# The window: pick your phone, tap Allow on it, speak.
cargo run --release -p sout-desktop

# The link-test CLI stays for scripted measurements.
cargo run --release -p sout-desktop -- discover
cargo run --release -p sout-desktop -- connect "Infinix X6812" --seconds 30 --wav test.wav
```

## Development

```powershell
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
```

Android builds with the Gradle wrapper in `apps/android` once that phase
lands.

## License

All rights reserved for now. A license decision is tracked before any
public release.
