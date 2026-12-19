# ADR 0001: Rust core on Windows, Kotlin companion on Android

Status: accepted

## Context

SŌT needs rocket-fast audio handling, a tiny bundle, and low idle
memory on Windows, plus a small microphone app on an Android 11 phone.
The phone captures and streams; the PC discovers, pairs, transcribes,
and types.

## Decision

- Windows logic in Rust, split into bounded crates around a
  platform-free `sout-core`.
- Android in native Kotlin with as few libraries as possible; the audio
  capture path may use a native low-latency module when measurements
  demand it.
- The UI shell stays replaceable: Slint is the candidate, proven by an
  early spike for Arabic/BiDi, transparency, and a non-activating pill
  before any full screens are built.

## Consequences

- One language owns performance-critical paths end to end.
- Core logic is testable without Windows, Android, or a network.
- UI framework risk is isolated behind a typed bridge.
