# Agent Effort Deck

A terminal instrument for governing AI agent models and reasoning effort.
Pump to sustain an agent's capabilities. Leave the pump alone and the deck
moves through effort levels, then through the model tiers you choose.

![AED terminal recording. The operator pumps, recovers from critical charge, then downgrades and promotes.](docs/pump.gif)

## Try the pump

Install from this checkout with Rust 1.88 or later.

```sh
cargo install --locked --path .
aed
```

Press **Space** or click **Pump**. Press **Q** to quit. The demo uses sample
Opus, Sonnet, and Haiku tiers and needs no agent credentials. To see the
critical state quickly, try `aed demo --initial 10 --cycle 15 --grace 5`.
The gauge adapts to a narrow or short pane. Use `--reduced-motion`,
`--no-mouse`, or `NO_COLOR=1` for terminal preferences.

## Run with Claude Code

```sh
aed models claude
aed run claude
aed run claude --tiers sonnet,haiku --events ./aed-experiment.jsonl
```

The default tiers are `opus,sonnet,haiku`, each with the effort levels
Claude Code reports for it. AED starts the installed `claude` CLI in
headless stream-json mode with your existing sign-in and settings. The
session runs in the current directory and is not saved for resume.
This path was exercised with Claude Code 2.1.333 on WSL2.

Claude Code applies a new target from the agent's **next model call**,
including inside a running turn. When the deck downgrades during a long
tool-using turn, the following response comes from the lower tier. The
session readout shows the configuration Claude Code confirmed and the
model that served the latest response. AED refuses model switches it did
not issue, keeps `/model`, `/effort`, `/fast` and similar commands out of
the composer, removes the delegation tools, and re-reads the host settings
after each turn so drift is reported and restored. Tool approvals appear
in AED; press **Y** to allow once or **N** to decline.

## Run with Codex

```sh
aed models
aed run codex
aed run codex --tiers gpt-6.2-sol,gpt-6-luna --events ./aed-experiment.jsonl
```

Use model IDs from your own catalog and order them from highest to lowest
for your experiment. Without `--tiers`, AED uses the host's default model
as a single tier. AED uses the installed Codex CLI and its existing sign-in.
The managed path was exercised with Codex CLI 0.172.0 on WSL2.

In both hosts, press **Enter** to compose and **Enter** again to send. Use **Tab** for the
response view, **PgUp/PgDn** to read back, and **F2** to pump while typing.
**Esc** leaves the composer or interrupts an active turn. **Ctrl+C** closes
the session. The agent can read the gauge and send a power request. Charge
comes from the operator.

The gauge shows the target. With Codex, the session readout shows the
confirmed host configuration and the settings selected for the current or
last turn. AED applies Codex changes at the next submitted turn and leaves
a running turn in place. Codex can report a model reroute. Backend
execution details are otherwise unverified.

## Operating rules

- Each model starts with a full 0–100% range on entry. Charge maps to that
  model's effort list with a small gap between the falling and rising
  thresholds. The default full range drains in 90 seconds, and one stroke
  supplies six percentage points.
- At zero charge the deck gives the operator ten seconds to recover. An
  unresolved critical state enters the next model at full charge. At the
  last tier it blocks new turns until an operator pumps. Existing turns
  can finish.
- After a downgrade, three strokes that reach full charge while in the
  top 5% promote one tier. Dropping below 95% clears the promotion count.
  Use `aed --help` to tune the timing and stroke size.
- A held key supplies one stroke. Terminal autorepeat arrives faster than
  a person taps, so pumping takes distinct presses or clicks.

For Codex, AED owns an isolated App Server connection and a fresh, in-memory thread.
It disables and checks Codex's native delegation flags. The first client
supports ordinary one-time command approvals. Other approval prompts may
require the native client. Existing Codex sessions and host configuration
remain available for ordinary use. A process with independent shell or API
access can start work outside AED's authority.

Use `aed demo --json` for a headless starting snapshot, `aed models
[claude|codex] --json` for a host catalog, or `--events PATH` for a new local JSON Lines file of
turn and resource transitions. Virtual charge represents the control
policy. It has no physical or cognitive unit.

[Integration notes and evidence](docs/engineering.md) · [MIT license](LICENSE)
