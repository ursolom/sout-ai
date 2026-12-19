# Contributing

This repository is public and is the project's showcase. Every branch,
commit, and pull request is reviewed as if a future employer or user will
read it, because they will.

## Workflow: GitHub Flow, strictly

`main` is always buildable and releasable. All work happens on a
short-lived branch, lands through a pull request, and the branch is
deleted after merge. No exceptions, no long-lived `develop` branch.

### When to branch, and when not to

Create a branch only for a real, self-contained unit of work:

- a feature with a clear outcome (`feat/fast-audio-link`),
- a bug fix with a reproduction (`fix/audio-stop-on-disconnect`),
- a focused chore with its own review value (`chore/ci-android-build`).

Do not branch for trivia. A typo, a one-line comment, or a rename that
rides along with other work goes into the branch already open for that
area, or waits until there is one. A branch for a change nobody would
review on its own is noise, and noise hides the work that matters.

Rules:

- One branch, one problem. Unrelated changes never share a branch.
- Branch names: `feat/`, `fix/`, `docs/`, `chore/`, `perf/`, `test/`
  plus a short slug. No personal names, no dates, no `wip`.
- A branch lives days, not weeks. If it cannot merge within a few days,
  split it: land the smallest useful slice first, behind the existing
  interfaces, and follow up.
- Rebase on `main` before requesting review. Conflicts are the author's
  problem, never the reviewer's.
- Delete the branch after merge.

### Pull requests

- Small and focused: one problem, reviewable in one sitting. If a PR
  needs a map to review, it is two PRs.
- The description states: the problem, the solution, how to test it,
  the tests actually run with their real results, and the risks with a
  rollback path. Use the template; empty sections are not acceptable.
- Draft PRs are for early feedback on direction, not for parking work.
- CI must be green before merge. A red check is fixed on the branch,
  never merged around.
- Review your own diff first, line by line, before asking anyone else.
  No debug leftovers, no commented-out code, no unrelated formatting.
- Merge with rebase to keep the commit history meaningful.

### Branch protection on `main`

- No direct pushes after the bootstrap commit.
- Pull request required, with required status checks (Rust and Android
  CI) passing before merge.
- Force pushes and branch deletion are blocked.

## Commits

Conventional Commits, subject under 100 characters, imperative mood:

```
feat(core): reject dictation start while disconnected
fix(audio): stop capture after connection loss
test(pairing): reject expired approval requests
perf(android): reuse datagram buffers while streaming
```

- Each commit is one logical change that builds on its own.
- The body, when needed, explains why the change exists and what was
  traded off. It never repeats the diff.
- Commit count is not a goal. Meaningful history is.
- No `wip`, `fix stuff`, or `update` subjects. Ever.

## Code principles

- Small modules with one owner. `sout-core` owns application logic;
  UI, network, audio, speech, and platform code talk to it through
  ports. No circular dependencies between crates.
- Reuse before writing: if a helper would serve two call sites, it
  lives in the owning module with a clear name. Copy-paste is a bug
  waiting for its second copy.
- Every queue and buffer is bounded. No unbounded channels in the
  audio path, no allocations in the hot path, no work on the UI
  thread that can block.
- Performance is measured, not claimed. Latency, memory, and bundle
  size changes come with numbers from a real device or CI.
- Never log audio, transcripts, or secrets.

## Comments

Comments are welcome and expected, in one consistent style:

- Explain why, and the non-obvious decision. The code explains what.
- Short and simple: one or two lines in plain language. A comment that
  needs a paragraph belongs in `docs/` or an ADR, linked from the code.
- Document every public item: what it guarantees, what it costs, and
  what can fail.
- Mark deliberate trade-offs where they happen, so the next reader
  does not "fix" them by accident.
- No commented-out code, no TODO without an issue, no narration of
  obvious lines.

## Tasks

Work is planned as tasks in `docs/ROADMAP.md` and tracked as issues
using the templates in `.github/ISSUE_TEMPLATE/`. Every task states
its outcome and acceptance criteria before code starts. A phase is
done only when its criteria pass on real devices.
