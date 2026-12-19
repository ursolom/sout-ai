# Status

## Slice 1 — Fast phone-to-PC audio link

- [x] Repository bootstrap: docs, conventions, architecture boundaries
- [x] `sout-protocol`: v1 frame codec and control messages, unit tests
- [x] `sout-audio`: bounded frame ring, loss/jitter stats, WAV test writer
- [x] `sout-network`: mDNS discovery by name, TCP control, UDP receiver
- [x] `apps/desktop`: link-test CLI with live stats
- [x] `apps/android`: advertise by name, Allow prompt, 10 ms UDP mic stream
- [x] Measured on the target phone and PC (latency, jitter, loss)
- [x] AAudio native capture (ADR 0002), AudioRecord fallback
- [ ] Secure pairing protocol (current code is display-only)

## Verification log

| Date | Check | Result |
|---|---|---|
| 2026-12-19 | Repository created empty on GitHub, access verified | Pass |
| 2026-12-19 | `cargo test --workspace` + clippy `-D warnings` | Pass; UDP loopback assertions skipped where the sandbox forbids UDP |
| 2026-12-19 | CI on GitHub: Rust Windows + Linux, Android APK | Green; APK artifact published |
| 2026-12-19 | Real device, Infinix X6812, 30 s stream | 2985 frames, 0 lost, jitter 0.39 ms, control RTT 5.5 ms, audio clear |
| 2026-12-19 | Bug found on device | Phone stopped advertising after a session; fixed by re-registering mDNS |
| 2026-12-19 | AAudio capture slice | Built; before/after measurement on device pending |

## Try the link

Always measure the release build. The debug build is unoptimized
and its numbers say nothing about the shipped app.

1. Install the APK from the CI artifact, open the app, allow the
   microphone, tap **Start advertising**.
2. On the PC, same Wi-Fi:
   `cargo run --release -p sout-desktop -- discover`
3. Connect by name and approve on the phone:
   `cargo run --release -p sout-desktop -- connect "<phone name>" --seconds 30 --wav test.wav`
4. Speak. The CLI prints control RTT, the capture engine with its
   buffer depth, an estimated mouth-to-PC latency, then frames,
   loss, duplicates, and jitter. Play `test.wav` to hear what arrived.

## Measuring capture latency, before/after

The two device clocks are not synced, so the CLI estimates latency
by summing the known stages: phone capture buffer + 10 ms frame +
half the control RTT. Compare like with like on the same phone,
same Wi-Fi, same position:

1. Before: with the previous APK, run the connect command above.
   It reports `audiorecord` with unknown buffer depth — that unknown
   is the point; note RTT, jitter, and loss as the baseline
   (2026-12-19 baseline: RTT 5.5 ms, jitter 0.39 ms, 0 lost).
2. After: install the new APK and run the same command. It should
   report `aaudio`, the native rate (usually 48000), burst and
   buffer frames, exclusive/shared, and mmap/legacy, plus the
   estimated mouth-to-PC latency.
3. Run connect twice in a row without touching the phone. The
   second run must find the phone again — that is the advertising
   fix proving itself.
4. Acceptance: estimated latency in the low tens of ms or better,
   zero or near-zero loss, jitter under 1 ms, clear audio in the WAV.
