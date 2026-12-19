# ADR 0002 — AAudio native capture on Android

Status: accepted, 2026-12-19.

## Context

The first link slice proved the network is not the bottleneck. On the
target phone (Infinix X6812, Android 11) a 30 s stream delivered 2985
frames with zero loss, 0.39 ms jitter, and 5.5 ms control RTT. What
remains unmeasured and almost certainly dominant is capture latency:
how long sound sits in Android buffers before our code sees it.

The slice used `AudioRecord` at 16 kHz with the minimum buffer. That
path goes through AudioFlinger's record thread and Java-layer buffers.
Published guidance puts a floor under it: buffers of 2–4× the minimum
can push input latency past 100 ms, and sub-20 ms input is effectively
unreachable from the Java layer.

## Options

### AudioRecord, tuned harder

Smallest legal buffer, urgent-audio thread. Already done. The buffer
the HAL fills before we read is outside our control, and 16 kHz is not
the device rate, so the framework resamples on a slower path.

### Oboe

Google's C++ wrapper over AAudio (API 27+) with OpenSL ES fallback,
device-quirk handling, and its own sample-rate converter. It is the
recommended entry point in Android's low-latency checklist. Cost: an
external dependency to vendor or fetch, more APK size, and a second
resampler we do not control. Our minimum SDK is 30, so the OpenSL ES
fallback would never run.

### AAudio directly (chosen)

AAudio is in the NDK, no dependency. With
`AAUDIO_PERFORMANCE_MODE_LOW_LATENCY`, exclusive sharing, a data
callback, and a buffer of two bursts, it can take the MMAP path:
samples land in shared memory the DSP reads, skipping the mixer.
Android's own OboeTester numbers show why each knob matters
(round-trip): full checklist ≈ 20 ms, shared instead of exclusive
≈ 26 ms, non-native 44.1 kHz ≈ 160 ms, oversized buffer ≈ 53 ms,
no low-latency mode ≈ 205 ms.

## Decision

- Native capture in a small C++ NDK module (`libsout_capture.so`),
  AAudio directly. Rust-over-JNI was rejected for this slice: it adds
  a cross-compile toolchain to CI for a few hundred lines that must
  sit next to AAudio headers anyway.
- Request low-latency mode and exclusive sharing; if exclusive open
  fails, retry shared rather than failing dictation.
- Do not set a sample rate. The device opens at its native rate
  (almost always 48 kHz); forcing 16 kHz takes the slow resampling
  path inside the framework.
- Downsample native rate → 16 kHz ourselves in the callback with a
  phase-accumulator linear interpolator. At 48 kHz that is exact 3:1
  decimation with interpolation between neighbours, which is cheap
  (one multiply-add per output sample) and adds no buffer delay.
  A polyphase FIR would sound cleaner but delays the signal by its
  group delay; for speech recognition the trade favours latency.
- Buffer size = 2 × frames-per-burst, per Android guidance.
- The callback only downsamples into a preallocated SPSC ring. A
  sender thread owns the UDP socket. No allocation, no locks, no
  network I/O in the callback.
- Wire format unchanged: 10 ms frames, sent twice, deduped by
  sequence. Smaller frames would cut accumulation delay but double
  packet rate for at most 5 ms; revisit after measuring.
- `AudioRecord` stays as fallback if the native library or stream
  fails to open, so dictation never hard-fails on an odd device.
- The phone reports engine, native rate, burst, and buffer size to
  the PC (`STREAMING` control line) so the CLI can estimate
  capture-plus-network latency instead of guessing.

## Consequences

- CI must build the NDK module; the Android job needs an NDK present.
- Exclusive streams disconnect more easily (another app grabbing the
  mic). The error callback stops the stream cleanly; the next Start
  reopens it.
- Expected gain is in capture delay, not the network: from an
  unmeasured AudioRecord buffer (tens of ms) toward one burst plus
  one 10 ms frame. The before/after measurement on the target phone
  is the acceptance test, documented in `docs/STATUS.md`.
