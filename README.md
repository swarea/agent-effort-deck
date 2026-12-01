# Agent Effort Deck

A terminal instrument for governing AI agent models and reasoning effort.
Work the instrument to sustain a real agent's capabilities. Leave it alone
and the deck moves down through effort levels, then through the model
tiers you choose.

![AED terminal recording. The operator pumps, recovers from critical charge, then downgrades and promotes.](docs/pump.gif)

## Try it

Install from this checkout with Rust 1.88 or later.

```sh
cargo install --locked --path .
aed
aed demo --instrument stove
```

Press **Space** or click the control. Press **Q** to quit. The demo uses
sample Opus, Sonnet and Haiku tiers and needs no agent credentials. To see
the critical state quickly, try `aed demo --initial 10 --cycle 15 --grace 5`.
The gauge adapts to narrow or short panes. Use `--reduced-motion`,
`--no-mouse`, or `NO_COLOR=1` for terminal preferences.

## Instruments

- **Pump.** Each stroke supplies six points at once. Sustaining a model
  takes about one stroke every five seconds while the agent works: short,
  attentive operation.
- **Stove.** Each log holds 35 points, catches after three seconds and
  burns down over time, strongest at first. The firebox holds three logs.
  Sustaining a model takes about a log every half minute: longer, more
  relaxed operation, planned ahead.

## Run with Claude Code

```sh
aed models claude
aed run claude
aed run claude --tiers sonnet,haiku --instrument stove
aed sessions
aed run claude --resume
```

The default tiers are `opus,sonnet,haiku`, each with the effort levels
Claude Code reports for it. AED starts the installed `claude` CLI in
headless stream-json mode with your existing sign-in, settings, hooks and
permission rules. Verified with Claude Code 2.1.330–2.1.333 on WSL2.

Claude Code applies a new target from the agent's **next model call**,
including inside a running turn. Model and effort change together in one
host request and AED confirms them with the host. The session readout
shows the confirmed configuration and the model that served the latest
response, and warns if they differ. AED refuses model switches it did not
issue, keeps `/model`, `/effort`, `/fast` and similar commands out of the
composer, removes the delegation tools, and re-reads the host settings
after each turn so drift is reported and restored. Tool approvals appear in
AED; press **Y** to allow once or **N** to decline.

Each session is saved natively. AED records its working directory, tiers,
timing and the exact deck position, so `aed run claude --resume [ID]`
continues the same conversation under the same deck. Resuming never
refills the deck, and a resumed session keeps its tiers and timing. Opening
the session with plain `claude --resume` runs it without AED's governance.

## Run with Codex

```sh
aed models
aed run codex --tiers gpt-6.2-sol,gpt-6-luna
```

Use model IDs from your own catalog, highest first. Without `--tiers`, AED
uses the host default as a single tier. AED owns a private Codex App Server
and a fresh in-memory thread, and applies changes at the next submitted
turn; a running turn keeps its settings. Codex can report a model reroute.
Verified with Codex CLI 0.172.0 on WSL2. Codex threads are not resumable
in AED yet.

## Operating the deck

In both hosts, press **Enter** to compose and **Enter** again to send.
**Tab** switches to the response view, **PgUp/PgDn** read back, and **F2**
works the instrument while typing. **Esc** leaves the composer or
interrupts a turn. **Ctrl+C** closes the session.

- Each model starts with its own full range. Charge maps to that model's
  effort list with a small gap between falling and rising thresholds.
- A full range drains in 90 seconds while the agent works. While it waits
  on you, for a prompt or an approval, the deck runs at a quarter of that
  rate (`--idle-drain`, 0–100).
- At zero charge you have ten seconds to recover. Then the deck enters the
  next model at full charge. At the last tier, new turns wait until you
  recharge; a running turn can finish.
- After a downgrade, 18 points supplied beyond full, while in the top 5%,
  promote one tier: three pump strokes, or a well-fed stove.
- The agent can read the deck with `aed_status` and file a request with
  `aed_request_resources`. A request shows its age on the instrument and
  is marked met when the deck rises above where it stood. It never adds
  charge.
- In terminals with the kitty keyboard protocol a held key is one stroke.
  Elsewhere AED ignores presses within 70 ms of the previous one, so a
  hold gives at most two strokes: the press and the first repeat.

Use `aed demo --json` for a headless snapshot, `aed models [claude|codex]
--json` for a host catalog, or `--events PATH` for a local JSON Lines log
of deck and host transitions, with per-call token counts. Logs contain no
prompts or replies. Virtual charge represents the control policy. It has no
physical or cognitive unit. A process with independent shell or API access
can start work outside AED's authority.

[Integration notes and evidence](docs/engineering.md) · [MIT license](LICENSE)
