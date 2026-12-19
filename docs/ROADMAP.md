# Roadmap

Work is split into tasks. Each task is one branch and one pull request,
with an outcome and acceptance criteria agreed before code starts.
Phases land in order; a phase is done only when its criteria pass on
the target phone and PC, not when the code compiles.

## Phase 1 — Fast phone-to-PC audio link (in progress)

| Task | Outcome | Acceptance |
|---|---|---|
| Discovery by name | PC lists phones on the LAN by name | Phone appears within 5 s on the home router |
| Allow pairing | Phone approves the PC with a comparison code | Wrong code or Deny means no stream |
| UDP audio stream | 10 ms frames, duplicated, deduped on PC | 60 s of speech arrives intact as WAV |
| Link measurement | RTT, jitter, loss printed live | p50 mouth-to-PC latency recorded on real devices |

## Phase 2 — Secure pairing and reconnect

| Task | Outcome | Acceptance |
|---|---|---|
| Pairing protocol ADR | Reviewed protocol, no hand-rolled crypto | MITM and replay cases written down |
| Trusted devices | Remembered phone reconnects alone | Reconnect under 3 s, Forget works |
| Encrypted audio | Session keys from pairing | Capture on LAN shows no readable audio |

## Phase 3 — Capture latency

| Task | Outcome | Acceptance |
|---|---|---|
| AAudio/Oboe capture | Native low-latency input on Android | Capture latency inside the 40 ms budget |
| Latency benchmark | Repeatable measurement script | p50/p95/p99 recorded per release |

## Phase 4 — Speech engine

| Task | Outcome | Acceptance |
|---|---|---|
| Model benchmark | Egyptian models compared on real voice | WER and speed table, choice documented |
| ASR integration | Selected model runs on PC, offline | Text under 700 ms after speech ends |
| Text cleanup | Rules only: punctuation, numbers, dictionary | No LLM, every rule toggleable and tested |

## Phase 5 — Desktop experience

| Task | Outcome | Acceptance |
|---|---|---|
| Text injection | Unicode input at the cursor | Works in target apps, focus changes are safe |
| Hotkey and tray | Toggle dictation, no keyboard hook | No keylogging surface, tray state is clear |
| Liquid Glass UI | Pill and windows per design spec | RTL/BiDi correct, pill never steals focus |

## Phase 6 — Release

| Task | Outcome | Acceptance |
|---|---|---|
| Windows installer | Small, signed, model pinned by hash | Clean install dictation works offline |
| Android release | Signed APK, minimal permissions | Installs and pairs on the target phone |
| Performance pass | Bundle, RAM, idle CPU measured | Numbers published in STATUS.md |
