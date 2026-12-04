# Contributing

The [organization guide](https://github.com/swarea/.github/blob/main/CONTRIBUTING.md)
covers issues, pull requests and the
[commit format](https://github.com/swarea/.github/blob/main/docs/commit-format.md)
(`type: subject`). This file adds what is specific to AED.

## Verify

```sh
scripts/check.sh
RUSTUP_TOOLCHAIN=1.88.0 scripts/check.sh   # the minimum supported Rust
```

The script runs formatting, Clippy, unit tests and terminal fixtures with
no account or model. Linux and macOS use `tests/session.py` for Claude Code,
Codex, Pi, OpenCode and Copilot CLI. Windows uses `tests/windows.py` for the demo, Codex fixture,
controller and process lifecycle. Install `pywinpty==3.1.2` for the Windows
fixtures. Run the script in Git Bash, or run it from PowerShell using
`bash scripts/check.sh`. CI uses Rust 1.88 on Linux, macOS ARM64 and
x86_64, and Windows.

A live check needs a signed-in host CLI and uses its quota. Run it in a
scratch directory, and record what it showed in
[docs/compatibility.md](docs/compatibility.md) with the date, host version,
models and settings, and what the run does not establish.

## Where things live

| Path | Owns |
| --- | --- |
| `src/engine.rs` | The deck: tiers, effort thresholds, grace, promotion. No host or terminal knowledge. |
| `src/instrument.rs` | How operator actions become charge over time. |
| `src/mechanism.rs` | Drawings of each instrument's working parts, read from its state. |
| `src/session.rs` | Operator-facing session state, AED's agent tools, and the `Agent` trait. |
| `src/process.rs` | Native child environment, protocol pipes and their framing, and process lifetime. |
| `src/claude.rs`, `src/codex.rs`, `src/pi.rs`, `src/opencode.rs`, `src/copilot.rs` | Everything host-specific: launch, catalog, configuration and confirmation, protocol messages, usage, versions. |
| `src/pi/aed.ts` | AED's Pi extension: AED's tools and tool approvals over Pi's extension UI protocol. AED writes it to a private file at launch. |
| `src/opencode/http.rs` | The loopback HTTP, event-stream and WebSocket client for the OpenCode server AED starts. |
| `src/store.rs` | Session records for `--resume`. |
| `src/control.rs` | Pairing and operating an open session's instrument from another pane. |
| `src/tui.rs` | Rendering and input. It uses host state and adapter-provided readouts. |
| `src/config.rs` | User appearance, controls and reusable tier lists. |

## When a host changes

Host knowledge belongs to its adapter and its fixture, so an update
usually touches only those:

1. Read the host's changelog or generated protocol types for the version,
   and run `aed models claude|codex|pi|opencode|copilot` to see the catalog it now
   reports.
2. Adjust the adapter. Prefer a capability check (a field the host
   reports, a confirmation it sends) over a version comparison, and stop
   with a clear error when a confirmation AED relies on is missing.
3. Update the fixture in `tests/session.py` to the new messages, and add
   a case for any new failure mode.
4. Run a short live session, then update the host's row and versions in
   [docs/compatibility.md](docs/compatibility.md). Leave earlier live
   entries as they were recorded.

## Experiments

`--events PATH --label TEXT` records a run: a header line (schema, AED
version, start time, host or simulation, tiers, timing, instrument, label)
followed by one line per state change. `scripts/trace.py LOG` summarises
it: operator actions, how long the deck spent at each capability as
targeted, confirmed by the host and observed in responses, operator actions by
host activity, critical and exhausted time, provider blocks by reported kind, how long each change took to be confirmed and then seen in
a response, and the host's own usage totals. It also gives each kind of
operator action per pane with its typical interval, how actions group
into bursts and the pauses between them, and whether each critical period
recovered, downgraded or exhausted. `scripts/rhythm.py` compares the
instruments under scripted rhythms in the demo, with no agent and no
account. `--svg OUT.svg` draws the
same run as a self-contained trajectory, and `--json` prints the summary
for tabulating repeated runs. Keep a task's verification beside its log,
and compare runs only within one host.

## Recordings

`scripts/record.py` captures AED from a Unix pseudo-terminal with Python
3.11+, Pillow, and pyte. Install DejaVu Sans Mono or supply a monospaced
font with `--font` and optionally `--bold-font`.

```sh
cargo build --locked --release
python scripts/record.py --list
python scripts/record.py pump horizontal
python scripts/record.py instruments looks sessions
python scripts/record.py --all
```

[The recording manifest](scripts/recordings.toml) holds the terminal sizes,
rendering profiles, and input scripts. A scenario names its AED arguments,
its output file, and actions such as `see` (wait for visible text), `tap`,
`hold`, `mouse`, `resize`, and `pair`. The file extension selects a PNG
still or a GIF. `--all` covers the public demos and fixture captures. The
optional `resize` scenario is for checking layout transitions.

Use the same scenario, dimensions, and palette for visual comparisons.
The `gallery` group reuses the still scenarios at a larger pane size
and crops the working parts in terminal cells.
The recorder draws Braille and block glyphs on its cell grid and obtains
other glyphs from the chosen font. Its PNGs show the application output
at the recorded cell dimensions. Check a real terminal when changing
glyph sets or a terminal protocol.
```sh
python scripts/record.py --aed /path/to/earlier/aed --size 66x14 --output-dir before pump-still
python scripts/record.py --size 66x14 --output-dir after pump-still
```

The fixture captures reuse the Codex protocol fixture in `tests/session.py`.
`docs/live.gif` is an authenticated Claude Code session and uses quota
when re-recorded. Use an ad hoc capture with `--output`, repeated
`--step` JSON arrays, and `--command` followed by AED and its arguments.
Review live output for account information, private prompts, and local
paths before publishing it.

## Packaging

`scripts/package.sh --snapshot` defaults to the Rust host target. On
Windows, use `python scripts/package.py --snapshot` for a ZIP. Pass
`--target x86_64-unknown-linux-musl` for the static Linux build. The packager
needs Python 3.11 or later and builds from a clean committed tree. It checks
the archive and runs the executable outside the checkout when the target
can run locally. Keep snapshots local while the repository is unreleased.
