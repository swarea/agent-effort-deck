# Engineering notes

## Reference and choice

RDD 0.5.0 at `1a24d4c` uses an isolated, paginated App Server catalog,
explicit fixed/inherited values, and a native handoff. Its saved-session path
changes one independent request at a time. Its Claude Code hooks can advise
after a tool failure or rewrite an eligible delegated Agent call. Its Pi
extension sets the model and thinking level before an independent request
while leaving native selectors active. RDD's separate terminal scenes,
synchronized incremental output, terminal guards, structured previews,
fixture tests and recorded examples informed AED. The codebases are
independent. RDD runs a three-OS build matrix and describes target archives
and checksums. Its GitHub repository had no published release at review.
[README](https://github.com/swarea/rdd/blob/main/README.md) ·
[Agent integration](https://github.com/swarea/rdd/blob/main/docs/agents.md) ·
[Terminal controls](https://github.com/swarea/rdd/blob/main/docs/interaction.md) ·
[Distribution](https://github.com/swarea/rdd/blob/main/docs/distribution.md)

RDD's issues 3, 5, 7 and 9 each state a concrete capability to verify. The
paired PRs record decisions and observable outcomes including real CLI
smokes, approval precedence, recovery cooldowns, and provider errors. AED
uses the same evidence-first approach with an owned live client.
[RDD #4](https://github.com/swarea/rdd/pull/4) ·
[RDD #6](https://github.com/swarea/rdd/pull/6) ·
[RDD #8](https://github.com/swarea/rdd/pull/8) ·
[RDD #10](https://github.com/swarea/rdd/pull/10)

Rust keeps the engine deterministic and the deployment small. The engine
takes explicit elapsed time and resource additions. The pump maps a stroke
to an immediate addition. A future instrument can supply a different
sequence of additions as time advances. Crossterm handles raw input,
mouse, resize and terminal restoration. A direct text renderer updates
changed rows and handles the custom gauge geometry. Ratatui would supply
layout, widgets and a buffer diff. The current gauge and few layouts fit
a direct renderer. Two bounded pipe workers keep Codex I/O off the
operator's input loop. JSON Lines and process-scoped state avoid a server
or framework of our own. The local `aed` name was free on `work-dev`.
[Crossterm synchronized updates](https://docs.rs/crossterm/0.29.0/crossterm/terminal/struct.BeginSynchronizedUpdate.html)

## Integration evidence

| Surface | Observed or documented boundary | Decision |
| --- | --- | --- |
| Codex CLI / App Server 0.172.0 | The installed server generated TypeScript for `model/list`, `thread/settings/update`, `turn/start`, `turn/steer`, dynamic tools, and model reroutes. Native sign-in worked over private stdio. Live changes between turns preserved context. | First managed adapter. Require the settings notification before a changed turn. Keep steering and in-flight model calls outside the pump's control. |
| Claude Code 2.1.333 (`claude -p`, stream-json control protocol) | `initialize` returns the catalog with per-model effort lists and registers host hook callbacks and in-process MCP servers. `set_model` and `apply_flag_settings` change the running session. `get_settings.applied` reports the model, effort and ultracode state in force. Each assistant message carries the model that served it. A `PreModelSwitch` hook reports the switch source (`sdk`, `command`, `picker`) and can deny it. Permission prompts arrive as `can_use_tool`. The CLI uses the existing sign-in (`apiKeySource: none` on a subscription login). | Second managed adapter, and the finest boundary AED governs. Apply targets from the next internal model call, confirm with `get_settings`, refuse foreign switches, remove `Agent`, `Task` and `Workflow`, keep capability slash commands out of the composer, and re-read settings after each turn. |
| Claude Agent SDK 0.3.333 | The published declarations wrap the same CLI control protocol (`setModel`, `applyFlagSettings`, hooks, SDK MCP servers). | AED speaks the protocol directly from Rust. That avoids a Node runtime and keeps the native CLI and its sign-in. |
| Pi, OpenCode, Herdr and Orca | RDD records native Pi and RPC experiments. OpenCode documents owned SDK sessions and model switching. Herdr and Orca manage terminals and agent lifecycle. | Pi and OpenCode are plausible future adapters. AED treats workspace managers as terminal hosts. |

[Codex App Server](https://developers.openai.com/codex/app-server/) ·
[Codex source at 0.172.0](https://github.com/openai/codex/tree/rust-v0.172.0/codex-rs/app-server) ·
[Claude Code CLI](https://code.claude.com/docs/en/cli-reference) ·
[Claude Code hooks](https://code.claude.com/docs/en/hooks) ·
[Claude Agent SDK](https://code.claude.com/docs/en/agent-sdk/typescript#applyFlagSettings) ·
[Claude authentication for products](https://code.claude.com/docs/en/legal-and-compliance) ·
[Pi extensions](https://docs.pi.dev/latest/extensions) ·
[OpenCode SDK](https://opencode.ai/docs/build/sdk/) ·
[Herdr](https://herdr.dev/tui/docs/agents/) ·
[Orca](https://orca.dev/docs/model/agents-sessions)

### What happened live: Claude Code

A protocol probe and then AED itself ran against Claude Code 2.1.333 on
WSL2 in an empty scratch directory, with the deck at `sonnet,haiku`,
30% initial charge, a 40-second cycle and 2 seconds of grace.

- A `/model opus` sent as a prompt reached `PreModelSwitch` with source
  `command` and was denied. AED-issued switches arrive with source `sdk`.
  AED now refuses capability commands before they reach the host.
- A `set_model` sent while a turn was running a sequence of Bash calls
  took effect at the next model call of the same turn. The response
  before it reported Haiku, the responses after it Sonnet.
- In AED's own session the effort target fell from medium to low after
  4 s and Claude Code confirmed it 0.2 s later. Grace expired at 14 s and
  the deck moved to `haiku / max`. Claude Code confirmed it at 15 s and
  the next response in the same turn reported `claude-haiku-5-5`. The
  agent called `aed_status` once and filed one resource request, neither
  of which changed charge or strokes.
- After the operator pumped out of exhaustion, a second turn on Haiku
  recalled a marker set before the switch.

Prompts and replies stayed out of the event log. The run shows the
configured settings and the served model. It does not measure task
quality, cache reuse or effort as executed by the backend; Claude Code
reports effort as configuration only. A model switch inside a turn can
forfeit the prompt cache, and `PreModelSwitch` input carries an estimate
of that cost for later tuning.

### What happened live: Codex

On WSL2, the local Codex catalog advertised ten visible models.
AED started a single ephemeral thread, using `gpt-6.2-sol / low` for the first
turn. The agent called `aed_status`, asked for greater effort, and held a
marker in context. The resource request left the input stroke count at zero.
At the end of grace the target became `gpt-6-luna / max` while the previous
turn's setting was still visible. The next submission waited for the changed
settings notification. That turn recalled the marker and read a local text
file using Codex's shell. Both turns completed. Codex exposed token usage
and emitted no model reroute in this experiment. The result establishes
continuity and host-level configuration, with backend model and reasoning
execution still unverified. It gives no estimate of task quality or cache
effects.

The 42×28 recording comes from actual AED output in a Linux PTY. A separate
45-column Herdr pane smoke verified focus-independent decay and keyboard
pumping. The fixture exercises the PTY and Codex wire without model usage.

## Governing boundary

### Claude Code

AED owns the `claude -p` process and is the only client on its control
channel. Its `PreModelSwitch` callback allows a switch only when the
source is `sdk` and AED is applying that model. A failed callback blocks
the switch. `--disallowedTools Agent,Task,Workflow` removes delegation;
AED closes the session if a turn's tool list still contains one. AED sets
`ultracode` off with every effort change and refuses a session that
reports it on. Effort has no switch hook, so AED re-reads
`get_settings` after every turn, reports drift and restores the target.
The AED MCP tools are served in-process and pre-approved. Other tools ask
the operator through `can_use_tool`, and the user's existing permission
rules still apply.

The session uses the user's own settings, hooks and MCP servers, and
`--no-session-persistence`. A shell command can still start another
`claude` process or reach the API with the same credentials; that work
is outside the managed session.

### Codex

AED is the sole client of a private stdio App Server and is the only component
that issues model and effort commands to it. The operator enters work through
the AED terminal. Its resource tools can return a snapshot or display a
bounded power request. The session instruction is sent at startup. Tick
traffic stays local. AED checks both native delegation flags on the running
thread and excludes the advertised `ultra` effort, which Codex associates
with proactive delegation. A tool on another thread cannot use AED's
resource tools. Shell commands, user-installed MCP servers, independent
credentials and other processes are governed by their host and operator.
AED's boundary is the managed thread.

AED uses workspace-write and requests user review of native approvals.
It presents a pending command's details and supports a one-time approval or
decline. It can decline file-change and unsupported command variants, and
returns an error for protocol requests outside its UI. Saved-session
attachment, plan-mode prompts, persistent approvals and recovery after a
controller restart are outside this client. An explicit settings rejection
keeps the old configuration and restores the draft. Missing confirmation
closes the managed thread. A host reroute stays separate from the allocation.

On focus loss or waiting for a tool, prompt, or approval, the clock continues
as long as the controller is alive. Elapsed time is monotonic and follows the
OS clock's suspend behavior. If a terminal multiplexer keeps the pane
running while the user detaches, the controller keeps draining in that pane.
A terminal close, interrupt or protocol disconnect ends the local managed
session. Each invocation owns one child and resource state, with no shared
control socket. An in-progress call keeps its turn settings unless the host
reroutes it. Files already changed by tools remain in the workspace.

## Verification and experiments

```sh
cargo +1.88.0 test --locked
cargo build --locked
python3 tests/session.py
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
```

Fixtures cover the Claude Code switch guard, settings sequencing, the
in-process AED tools, approvals, drift restoration and capability
commands, as well as paginated Codex discovery, missing delegation authority, request
rejection and retry, target changes during a pending approval, resource
request isolation, reroute reporting, credential-free JSON, mouse and key
input, resizing, signals, protocol disconnects and terminal restoration.
The deterministic engine tests check independent ranges, hysteresis, grace,
recovery, promotion and exhaustion. Interactive and live behavior was
verified on WSL2/Linux. macOS and Windows terminal behavior remains
unverified.

Terminal key autorepeat arrives as presses 25–50 ms apart, which would
let a held Space fill the gauge in about a second. Without the kitty
keyboard protocol a terminal cannot mark repeats, so AED ignores a press
that follows the previous one within 70 ms. A hold supplies one stroke,
and taps up to about 14 per second each count. Mouse clicks are distinct
events.

A 90-second range and six-point strokes imply one stroke per 5.4 seconds
to sustain charge. That is an initial tuning choice. Capture an
`--events` file for a fixed task, then repeat with a larger cycle duration
or a fixed single effort band for comparison. Compare confirmed turn
settings, pending time, input strokes, usage and outcomes. The local log
omits prompts, replies, paths, tool arguments and resource request text.
A simulation run checks mechanics. A host run measures what is observable
for that host and account. Model switches may change context limits,
compaction, cache reuse and latency. Those outcomes need paired trials;
this smoke did not characterize them.
