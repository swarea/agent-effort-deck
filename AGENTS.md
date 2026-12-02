# Agent Effort Deck

Guidance for anyone, person or coding agent, developing this repository.
`README.md` says what AED is; `CONTRIBUTING.md` and the
[organization guide](https://github.com/swarea/.github) cover the rest.

## Identity

An interactive terminal instrument for governing AI agent models and
reasoning effort. The operator's interaction changes what a real agent runs
on. Keep the instruments playful and the engineering exact.

## Boundaries that matter

- `src/engine.rs` is deterministic and knows nothing about hosts or the
  terminal. Charge is AED's control quantity, not a measure of tokens,
  computation or quota. Tier order is the operator's policy.
- Instruments (`src/instrument.rs`) differ in mechanics, not appearance.
- Host knowledge lives only in `src/claude.rs`, `src/codex.rs`,
  `src/pi.rs` (with Pi's extension, `src/pi/aed.ts`), `src/opencode.rs`
  (with its loopback client, `src/opencode/http.rs`) and `src/copilot.rs`
  and their fixtures in `tests/session.py`. Use the host's own terms,
  field names and boundaries: Claude Code, Pi and OpenCode apply settings
  from the next model call, Codex from the next turn, and Copilot CLI a
  model from the next turn and an effort from the next model call. Do not
  normalize unlike measurements. Pi, OpenCode and Copilot CLI support is
  experimental until a live run with a real model is recorded.
- Keep target, requested, confirmed and observed state apart. Never report
  a configuration the host did not confirm.
- The managed agent may read the deck and ask for resources. It never adds
  charge, changes its own model or effort, or regains delegation.

## Working here

- Verify with `scripts/check.sh` (CI runs it with Rust 1.88).
- Commits use `type: subject` from the organization's commit format. A
  commit without a pull request records the verification actually run. No
  tool attribution trailers or footers.
- Live host checks use real quota; run them in a scratch directory and
  record lasting results in `docs/compatibility.md` with date and version.
  Leave earlier entries as recorded.
- The repository is public and AED is unreleased. Develop in the open on
  `main`; publishing releases, tags, packages or binaries waits for the
  owner's decision.
- Keep public documents about the software. Development transcripts,
  machine details and scratch material stay out of the repository.
