# Contributing

## Workflow

- One phase at a time, one problem per pull request.
- Branch from `main`: `feat/<scope>-<slug>`, `fix/...`, `docs/...`.
- `main` always builds. No direct pushes after the bootstrap commit.
- A phase is done only when its acceptance criteria pass on real devices.

## Commits

Conventional Commits, subject under 100 characters:

```
feat(core): reject dictation start while disconnected
fix(audio): stop capture after connection loss
test(pairing): reject expired approval requests
```

Each commit is one logical change that builds on its own. Commit count is
not a goal; meaningful history is.

## Code

- Senior-clean: small modules, clear ownership, no dead code.
- Comments explain why, briefly. Code explains what.
- `sout-core` owns application logic. UI, network, and platform code talk
  to it through ports; no circular dependencies between crates.
- Every queue and buffer is bounded. No unbounded channels in the audio
  path, no allocations in the hot path.
- Never log audio, transcripts, or secrets.

## Pull requests

State the problem, affected modules, tests run, acceptance criteria, and
risks with a rollback path. Use the PR template.
