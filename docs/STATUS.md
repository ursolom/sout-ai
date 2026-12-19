# Status

## Slice 1 — Fast phone-to-PC audio link

- [x] Repository bootstrap: docs, conventions, architecture boundaries
- [x] `sout-protocol`: v1 frame codec and control messages, unit tests
- [x] `sout-audio`: bounded frame ring, loss/jitter stats, WAV test writer
- [x] `sout-network`: mDNS discovery by name, TCP control, UDP receiver
- [x] `apps/desktop`: link-test CLI with live stats
- [x] `apps/android`: advertise by name, Allow prompt, 10 ms UDP mic stream
- [ ] Measured on the target phone and PC (latency, jitter, loss)
- [ ] AAudio/Oboe capture if AudioRecord latency misses the budget
- [ ] Secure pairing protocol (current code is display-only)

## Verification log

| Date | Check | Result |
|---|---|---|
| 2026-12-19 | Repository created empty on GitHub, access verified | Pass |
| 2026-12-19 | `cargo test --workspace` (9 tests) + clippy `-D warnings` | Pass; UDP loopback assertions skipped where the sandbox forbids UDP |
| 2026-12-19 | Android APK build | Not run: no Android SDK in the build environment |
| 2026-12-19 | Real-device link test | Pending owner devices |
| 2026-12-19 | `cargo fmt --check`, test, clippy after CI/rules pass | Pass locally; Android build runs in CI |

## Try the link

1. Open `apps/android` in Android Studio, run the app on the phone,
   allow the microphone, tap **Start advertising**.
2. On the PC, same Wi-Fi: `cargo run -p sout-desktop -- discover`
3. Connect by name and approve on the phone:
   `cargo run -p sout-desktop -- connect "<phone name>" --seconds 30 --wav test.wav`
4. Speak. The CLI prints control RTT, then frames, loss, duplicates,
   and jitter. Play `test.wav` to hear what arrived.
