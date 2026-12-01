# How AED works

AED is one process. It runs the instrument in your terminal and owns the
agent's CLI as a child process, speaking that CLI's own protocol over
private pipes.

```mermaid
flowchart LR
    operator(["Operator"]) -- "keys, mouse" --> instrument["Instrument<br/>pump · stove · clockwork"]
    instrument -- "charge over time" --> deck["Deck<br/>tiers, effort, grace, promotion"]
    deck -- "target model and effort" --> adapter["Host adapter"]
    adapter -- "settings, notes" --> host["Agent CLI<br/>claude -p · codex app-server"]
    host -- "confirmed settings, served model, usage" --> adapter
    host -- "aed_status, aed_request_resources" --> adapter
    adapter -- "requests, approvals" --> operator
    adapter -. "session record" .-> store[("~/.local/state/aed")]
```

The operator supplies charge only through the instrument. The agent reaches
AED only through its two tools, and AED reaches the agent only through its
settings and short notes. Nothing the agent sends changes the deck.

**The deck** (`src/engine.rs`) is deterministic. It takes elapsed time and
charge, never wall-clock reads or render frames, so the same inputs give
the same progression. Each model tier has its own 0–100% range mapped to
that model's effort levels, with a two-point gap between falling and
rising thresholds. At zero the deck turns critical for the grace period,
then enters the next tier at full charge. At the last tier it is
exhausted. Charge supplied beyond full, in the top 5%, accumulates; 18
points promote one tier.

**An instrument** (`src/instrument.rs`) turns operator actions into charge
over time. The pump adds its stroke at once. The stove queues a log, which
catches after three seconds and then releases its fuel exponentially with a
time constant of 25/90 of the cycle; the firebox refuses a fourth log.
Burning is computed exactly, so tick size does not change the result. An open
damper halves the stove's time constant, so the same fuel burns twice as
hot for half as long. The clockwork stores up to 120 points in a spring; a
turn adds 8 points times the spring's remaining slack, at most one turn per
90 ms, so a held key or a mouse drag across the control winds it steadily.
A governor releases the spring at 90% of the working drain rate until it
runs down. The deck and the instrument advance together in steps of at
most 50 ms, so a stalled terminal gives the same transitions as a steady
one.

While the deck is critical or exhausted, supplied charge accumulates and
ends the state only once it reaches 5%. A slow source running below the
drain rate cannot hold the deck at zero indefinitely.

**Deck time** runs at the working rate while the agent works, and at the
idle rate (25% by default) while it waits for a prompt or an approval. A
grace period runs on the same clock.

**A host adapter** (`src/claude.rs`, `src/codex.rs`) turns the deck's
target into host settings, confirms what the host applied, and reports
what it observed. The readout keeps four things apart:

| | Meaning |
| --- | --- |
| Target | what the deck calls for now |
| Requested | what AED last asked the host for |
| Confirmed | what the host reported it applied |
| Observed | the model the host reported serving a response |

A target that differs from the confirmed settings is shown as pending.
Nothing changes an inference request already in progress.

The deck's terms are AED's own. Charge is a control quantity, not a
measure of computation, tokens, quota or reasoning quality. A tier order
is the operator's policy, not a ranking published by a provider. Models
and effort levels come from the host's catalog at startup; AED reads a
model's effort levels in the order the host lists them, lowest first,
which is the order both hosts used in every catalog observed. Each host
also keeps its own terms: Claude Code has sessions and effort levels
(`effortLevel`), Codex has threads and reasoning effort
(`reasoningEffort`). A setting with the same name, such as `high`, is not
assumed to mean the same thing on another model or host.

## Claude Code

AED starts `claude -p` with stream-json input and output, a new session ID
or `--resume`, and the user's own settings, hooks, permission rules and
MCP servers. It is the only client on that control channel.

- **Applying a target.** One `apply_flag_settings` request carries model
  and effort, so no model call can start between them. AED then reads
  `get_settings` and treats its `applied` values as the confirmed
  configuration; the host was seen to accept an invalid effort without an
  error. Claude Code uses the new settings from the agent's next model
  call, also inside a running turn.
- **Refusing other switches.** A `PreModelSwitch` hook asks AED before any
  model switch. AED allows one only when the source is its own request for
  that model. A failed callback blocks the switch. `/model`, `/effort`,
  `/fast`, `/config`, `/ultracode` and `/advisor` are refused in the
  composer. Effort has no switch hook, so AED re-reads the settings after
  every turn and restores the target if they drifted.
- **Switches that get through.** A `PostModelSwitch` hook reports switches
  after they happen. One that AED did not make, such as an automatic
  fallback the pre-switch guard never sees, is counted and shown.
- **Delegation.** `--disallowedTools Agent,Task,Workflow` removes the tools
  that run work under other settings, and AED closes the session if a turn
  still lists one. AED sets ultracode off with every effort change.
- **Agent awareness.** An in-process MCP server offers `aed_status` and
  `aed_request_resources`, pre-approved. After a tool call, a `PostToolUse`
  hook adds one short note to the agent's context when its tier changed, a
  critical period began, or the operator recovered the deck after its
  resource request, each since it was last told. Ticks add nothing.
- **Approvals.** Other tools ask through `can_use_tool`; AED shows the
  request and answers allow-once or decline.
- **Observation.** Each response carries the model that served it. AED
  flags a served model that differs from the confirmed one after the first
  response following a change. Effort has no per-response attestation.
  Usage is kept as Claude Code reports it: `message.usage` for the latest
  response and `result.usage` for the turn, under their native field
  names. The version comes from `claude_code_version` in `system/init`.

## Codex

AED starts `codex app-server` over stdio with `multi_agent` and
`multi_agent_v2` disabled, confirms both are off for the thread, and is its
only client. The thread runs with workspace-write and on-request approvals
reviewed by the user.

- **Applying a target.** Before a turn whose settings differ, AED sends
  `thread/settings/update` and waits for the host's settings notification.
  A running turn keeps its settings; changes apply from the next turn.
- **Delegation.** The advertised `ultra` effort, which Codex associates
  with proactive delegation, is excluded from the deck.
- **Agent awareness.** `aed_status` and `aed_request_resources` are dynamic
  tools stored with the thread.
- **Approvals.** One-time command approvals are supported; file-change and
  other approval kinds can be declined.
- **Observation.** Codex reports confirmed settings and model reroutes.
  Usage is kept as Codex reports it: `tokenUsage.last` and
  `tokenUsage.total`, under their native field names, including
  `reasoningOutputTokens`. Codex identifies itself only by the `userAgent`
  string from `initialize`, which AED records unparsed. That string also
  names the operating system and terminal environment, so treat event
  logs and session records as local files.

## Host problems and shutdown

Both hosts report provider and account problems in their own terms: Claude
Code with an `error` kind on a response and `api_retry` while it retries,
Codex with an `error` notification carrying `codexErrorInfo` and
`willRetry`. AED shows the host's code with a plain grouping (usage limit,
rate limit, overloaded, sign-in, billing, context window, connection,
provider error, model unavailable), so an outage is not mistaken for the
agent's behaviour at a lower tier. A retry clears once output resumes.

On exit AED closes the host's input and waits for it to finish, then asks
its process group to terminate, and kills it only if it is still running.
Claude Code took about a second to exit after its input closed; ending it
sooner could cut off its last writes.

## Continuity

Both hosts keep the conversation in their own session storage. After a
session's first turn, AED records its native ID, working directory, tiers,
timing, the exact deck position and the instrument with its stored supply
(fuel and unlit logs, or a wound spring) in
`$XDG_STATE_HOME/aed/sessions/<host>-<id>.json`. The record is rewritten
atomically as it changes.

`--resume` restores the deck and the instrument, so resuming never refills
either. Deck and instrument time do not pass while AED is closed, and a
critical state resumes with the seconds it had left. Choosing a different
instrument on resume starts that one empty; the previous instrument's
supply stays behind. Timing cannot change on resume. The tiers cannot
either while the host still offers them; if the host has dropped a
recorded model or changed its effort levels, `--tiers` chooses new ones and
the deck keeps its tier position and charge, with the effort recomputed
from the bottom of the new tier.

An open session holds a lock file beside its record, so a second AED
refuses to open it. A lock left by a process that no longer runs is
replaced.

`aed watch [ID]` follows a session from another pane or a script: the deck
target, the host's confirmed settings and served model, the instrument's
stored supply, an open request, and whether an AED process holds the
session. `--json` writes one line per change. It reads only the record and
the lock, which the governing AED rewrites as they change (at most every
two seconds), so it can neither change the deck nor reach the agent.

## The boundary

AED governs the session it starts, through the host's supported
interfaces. It does not govern:

- other processes the agent starts with its shell, including another agent
  CLI using the same credentials;
- the same session opened with the native CLI, which runs ungoverned;
- MCP servers and hooks from the user's own configuration, which keep
  their own behaviour;
- what the provider executes for a configured effort.

AED is not a sandbox and does not try to be one.

## Timing and switching cost

At the defaults, keeping a working agent charged takes about one pump
stroke every 5.4 seconds or one log every 30 seconds.

A model switch can cost prompt-cache writes on the next call. Claude
Code's `PreModelSwitch` input estimates that cost for a full re-cache. In
practice each model's cache stayed warm for the session through its
lifetime (one hour reported), so switching back after a short excursion
cost only the context added since that model's last call. A natural
downgrade needs a full drain and grace, at least 100 seconds of working
time apart; a quick return after a downgrade takes operator surplus. AED
therefore has no switching cooldown. Effort changes kept the cache.
