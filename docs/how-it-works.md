# How AED works

AED is one process. It runs the instrument in your terminal and owns the
agent's CLI as a child process, speaking that CLI's own protocol over
private pipes.

```mermaid
flowchart LR
    operator(["Operator"]) -- "keys, mouse" --> instrument["Instrument<br/>pump · stove · clockwork"]
    instrument -- "charge over time" --> deck["Deck<br/>tiers, effort, grace, promotion"]
    deck -- "target model and effort" --> adapter["Host adapter"]
    adapter -- "settings, notes" --> host["Agent CLI<br/>claude -p · codex app-server · pi --mode rpc · opencode serve · copilot --headless"]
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
over time. The pump adds its stroke at once, scaled by how far its
chamber has refilled since the last stroke; the chamber refills in 0.4
seconds, a person's pace rather than a share of the cycle, so the pump's
rate has a ceiling of a stroke per 0.4 seconds however it is worked. The
refill runs from the press, whether or not the terminal reports releases,
so every input method pumps alike; a reported release only returns the
drawn handle. If a press arrives while the handle is still down, the
terminal is not delivering releases, and the handle springs back after
each stroke from then on. The stove queues a log, which
catches after three seconds, or one second when fuel is already burning,
and then releases its fuel exponentially with a
time constant of 25/90 of the cycle; the firebox refuses a fourth log.
Burning is computed exactly, so tick size does not change the result. An open
damper halves the stove's time constant, so the same fuel burns twice as
hot for half as long. The clockwork stores up to 120 points in a spring; a
turn adds 8 points times the spring's remaining slack, at most one turn per
90 ms, so a held key or a mouse drag across the control winds it steadily.
A governor releases the spring at 90% of the working drain rate until it
runs down. Constant output advances analytically through depletion,
grace, recovery and promotion. The stove splits at ignition and when
output crosses the drain rate. Between those boundaries, AED averages the
exact fuel release over short spans. Span length grows with the burn time
constant to bound catch-up work. Once the instrument runs out, AED
advances the remaining interval directly. Elapsed time comes from a
monotonic clock and includes delays while the process is scheduled out.
On Linux, kernel suspend time does not advance that clock. Rendering
reads the resulting state.

The flywheel stores angular speed. Each key tap increases speed by a
fixed impulse. A drag along the drive turns the rotor through a
freewheel. Moving forward faster than the rim pulls the rotor toward the
pointer's speed; a swipe across the whole drive in a third of a second
matches full speed. Slower movement slips. Moving backward brakes. Either
acts more strongly the farther the pointer moves. Terminals report drags
cell by cell, so each movement is timed from the previous report, and
reports less than 16 ms apart count as one burst rather than a faster
hand. A controller pane's drags keep their own timing. Speed decays
exponentially and generator output is proportional to speed squared.
AED integrates the supplied charge and rotor angle over elapsed time.
It splits advancement near the point where output matches drain and
stops subdividing once the rotor is at rest. At the default timing, a
full-speed rotor initially supplies three times working drain and holds
about 27 points of potential charge.

The accumulator stores up to 120 points and takes 10 per stroke.
The valve cycles from shut to open to metered and back to shut. Open
flow follows tank pressure, with a time constant of 10/90 of the cycle.
Metered flow caps delivery at 1.8 times the working drain, then follows
pressure once the tank holds fewer than 20 points. The leak is always
present and has a time constant of three cycles. AED integrates the
metered plateau and the exponential tail, splitting the tail near the
point where flow matches drain.

In paired 48-second demo runs at a 45-second cycle, each tank received
twelve strokes before opening. From 32% initial charge, opening fully
reached max effort for 49% of the run, while metering peaked at high.
From 88%, both reached max and metering held it for 91% of the run,
compared with 63% fully open. These scripted inputs compare recovery
and sustained delivery under working drain. Human operating patterns
and provider execution are outside the measurement.

The pendulum keeps the bob's place and speed as one point turning at a
fixed rate, a two-second swing whatever its width. A push adds a fixed
speed, a quarter of the widest swing's, in one direction, so it adds
fully to a bob passing the bottom moving away, little to one at the end
of its swing, and subtracts from one coming back. The swing's width
decays with a time constant of 0.3 cycles, 27 s at default timing, or
about 7% a swing, and its generator supplies 2.5 times working drain at
the widest swing, falling with the square of the width; AED integrates
that exactly, as for the flywheel. At default timing the widest swing
holds about 37 points, output passes working drain above about 63% of
the widest swing, and a well-timed push from rest stores about 2 points.
The flywheel values every tap alike; the pendulum asks when.

`python3 scripts/rhythm.py --phase` compares two schedules with the same
40 pushes at the same mean rate over 92 seconds from 60% charge at the
working drain: one pushes every 2.3 seconds and drifts through the
swing, the other moves each push to the next whole swing so all land at
the same point of it. In one run each, the locked schedule held a mean
charge of 86.9% and kept Opus at max 71% of the time and at high for the
rest, while the drifting one held 37.0%, spent 40% of the time at low and
was downgraded to Sonnet once. The pushes differed only in timing. A
script that knows the swing's period is not a person reading it, so this
shows what the mechanism rewards, not how well people time it.

At that timing a tap adds about 1 point from rest and 9 near full speed.
Holding exactly the working drain takes a tap each time the rotor falls
to about half speed, every 5.4 seconds for 6 points: the Pump's rhythm,
as for any instrument that only matches the drain. The Flywheel differs
at the edges. Four taps from rest reach the speed where output passes the
drain, a spinning rotor carries the deck through a pause, and taps at
high speed build a surplus that promotes. A quick swipe across the drive
from rest stores about 16 points, close to four taps, and a second
reaches near full speed. These figures follow from the model; how much
attention each rhythm takes from a person has not been measured.

Run `python3 scripts/rhythm.py --budget pump flywheel` for a
credential-free comparison. Each case starts at 60% charge and drains at
the working rate for 129.6 seconds on the default 90-second cycle. The
24 presses cover whole periods, and each burst is centred on the single
presses it replaces. Presses within a burst are 0.45 seconds apart,
enough for the Pump to refill. Every press was accepted.

| Presses per period | Pump mean charge | Pump high effort | Flywheel mean charge | Flywheel high / medium / low effort |
| --- | ---: | ---: | ---: | ---: |
| 1 per 5.4 s | 60.5% | 100% | 36.4% | 8% / 92% / 0% |
| 2 per 10.8 s | 60.6% | 100% | 38.2% | 8% / 92% / 0% |
| 3 per 16.2 s | 60.4% | 100% | 41.2% | 9% / 91% / 0% |
| 6 per 32.4 s | 60.5% | 80% | 40.6% | 7% / 91% / 2% |

All eight runs stayed on the top demo tier. The Pump's mean held within
the resolution of the charge samples, but the longest pauses cut time
at high effort. The Flywheel averaged more charge with spaced groups
of three than with single taps at this press budget. Groups of six still
let the deck dip into low effort. These are one scripted run per pattern
and instrument. Earlier comparisons used sparse charge samples and
different press schedules or budgets, so their means cannot isolate
grouping. The demo measures its own mechanics and target effort, with
no provider execution or evidence about operator attention.

While the deck is critical or exhausted, net charge accumulates when
supply exceeds drain. The deck recovers at 5%. A pump stroke applies its
charge immediately.

**Deck time** runs at the working rate while the agent works, and at the
idle rate (25% by default) while it waits for a prompt or an approval. A
grace period runs on the same clock. When the host reports a provider
block, such as rate limiting or unavailable credentials, deck time pauses.
The instrument still advances in elapsed time. A real response clears the
block. The provider manages its own retry and usage policy.

**A host adapter** (`src/claude.rs`, `src/codex.rs`, `src/pi.rs`,
`src/opencode.rs`, `src/copilot.rs`) turns the deck's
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

An agent can ask for resources and give a reason. The request stays
visible while a higher deck target awaits host confirmation, including
in the controller when there is room. The host confirmation refers to
the new configuration at that host's boundary. The request itself
changes no charge or settings.

The deck's terms are AED's own. Charge is a control quantity, not a
measure of computation, tokens, quota or reasoning quality. A tier order
is the operator's policy, not a ranking published by a provider. Models
and effort levels come from the host's catalog at startup; AED reads a
model's effort levels in the order the host lists them, lowest first,
which is the order every host used in every catalog observed. Each host
also keeps its own terms: Claude Code has sessions and effort levels
(`effortLevel`), Codex has threads and reasoning effort
(`reasoningEffort`), Pi has sessions, runs and thinking levels
(`thinkingLevel`), OpenCode has sessions, turns, steps and variants
(`variant`), Copilot CLI has sessions, turns and model calls and
reasoning effort (`reasoningEffort`). A setting with the same name, such as `high`, is not
assumed to mean the same thing on another model or host.

## Configure AED

`aed run claude`, `aed run codex`, `aed run pi`, `aed run opencode` and
`aed run copilot` start on the effective native model.
For a reusable multi-tier deck, add a preset to
`$XDG_CONFIG_HOME/aed/config.toml`. The default is
`~/.config/aed/config.toml` on Unix and `%APPDATA%\aed\config.toml` on
Windows. AED also reads an existing Windows configuration under
`%HOME%\.config\aed`.
Use the advertised IDs or aliases from `aed models HOST`, in the order
you want the deck to use them.

```toml
[deck]                  # the pace of every new managed session
cycle = 600             # seconds a full range lasts while the agent works
grace = 20              # seconds to recover at zero charge
idle_drain = 10         # percent of that drain while it waits for you

[presets.standard]
host = "claude"
tiers = ["sonnet", "haiku"]
cycle = 300             # a preset may set its own pace

[appearance]
gauge = "auto"          # auto, horizontal, vertical
gauge_fill = "solid"    # solid, segments
mechanism = "drawn"     # drawn, text
palette = "auto"       # auto, terminal, monochrome
view = "combined"      # combined, instrument
motion = "normal"      # normal, reduced

[appearance.colors]
charge = "#79bcc6"
warning = "#d99452"

[controls]
mouse = true

[controls.keys]         # each named action gets exactly these keys
operate = ["space", "f2"]
pump = ["1"]            # the instruments have no key of their own by default
stove = ["2"]
```

The bindable actions are `operate`, `secondary`, `next-instrument`,
`pump`, `stove`, `clockwork`, `flywheel`, `accumulator`, `pendulum`, `gauge-fill`, `compose`,
`conversation`, `details`, `focus`, `scroll-up`, `scroll-down`,
`scroll-end`, `approve`, `decline`, `refresh`, `interrupt` and `quit`.
Keys are names such as `space`, `enter`, `f5`, `pageup`, a character, or
`ctrl+` and `alt+` combinations. AED refuses a key bound to two actions,
and Ctrl+C always closes the session. In the composer, keys that type or
edit text stay text; an instrument key that types nothing, such as F2,
still works the instrument. Hints on screen follow the bindings.

`aed choose claude`, `aed choose codex`, `aed choose pi`,
`aed choose opencode` or `aed choose copilot` opens a numbered catalog.
Enter model numbers in tier order. For example, `2=low/high 1` selects
two levels for model 2 and all advertised levels for model 1.
`--save NAME` stores your selection alongside existing preferences.
Add `--instrument`, `--cycle`, `--grace`, or `--idle-drain` to capture
how you want to operate that policy. Execution access is checked by the host.

`aed presets` lists the policies. Start one with
`aed run claude --preset standard`. A preset sets the tier order and,
with `instrument = "stove"`, the instrument a new session starts with.
You select the native environment separately with `--host-home`.
On resume, AED keeps the saved tiers unless you pass `--preset` or
`--tiers`. It checks that the catalog still offers the recorded models
and levels and preserves their saved order. An alias is resolved against
the current catalog when you select a policy. Use a resolved ID when
you want to pin a model.

A look is a named set of appearance settings laid over your own for one
session or pane: `aed run claude --look quiet`, `aed control --look
compact`. AED comes with `workshop`, `compact` and `quiet`, and
`aed looks` lists them with your own:

```toml
[looks.night]
about = "dim colors for late work"
palette = "terminal"
motion = "reduced"
```

A look changes presentation only, never tiers, instruments or the deck.
Try one with `aed demo --look NAME`, or press **F7** in any pane to
step through them; `aed keys` lists every action and its keys.

The file is optional. Presentation flags such as `--gauge horizontal`,
`--instrument-only`, and `--palette monochrome` override the file and
any look for that invocation, and **F6** switches the gauge fill during a run. The
`auto` palette uses the terminal's available colors, including custom
semantic colors on 256-color and truecolor terminals.
The `terminal` palette uses the standard terminal colors. `NO_COLOR`
takes precedence over both. Appearance and control settings leave the
deck policy and native agent settings intact.

### Appearance

| Look | Arrangement |
| --- | --- |
| Default | Upright charge vessel in tall panes, with a horizontal meter where height is limited. Drawings sit beside the meter when there is room for their full readout. [Upright](pump.png) · [Horizontal](horizontal.png) |
| Workshop | Upright segments with drawn mechanisms. [Wide Workshop](workshop.png) |
| Compact | Horizontal meter with a text readout in a small pane. [Compact Stove](compact.png) |
| Quiet | Monochrome and reduced motion, with the mechanism described in text. [Quiet Accumulator](quiet.png) |

The orientation and fill are independent. For example,
`aed demo --gauge horizontal --gauge-fill segments --mechanism drawn`
pairs horizontal segments with the drawing. The ticks mark the starts of
the effort ranges and the arrow identifies the selected effort. The
charge readout names the active effort even when the scale has room only
for ticks.

Use `aed looks` to list built-in and custom looks. The **F7** preview
cycles in the current pane, then returns to its launching appearance.
Explicit CLI presentation flags stay in effect through previews. A
controller has its own appearance. [Custom light-terminal example](custom.png)

Drawn mechanisms use fine contours for the cases and moving parts.
Fill shows what is stored or moving through them. The Pump's seal
stays put as the piston moves through the chamber, and the Flywheel's
spokes turn within its rim. When space permits, the drawings use
six rows for details such as the liquid level in the Accumulator.
The Pendulum timing cue stays live with reduced motion. Use
`--mechanism text` for a text readout.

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
only client. App Server resolves its native sandbox, approval policy,
and approvals reviewer. AED supplies the thread's governed model and
effort, appends its tool instructions to native developer instructions,
and disables the agent's delegation features.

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

## Pi (experimental)

Pi support is tested against protocol fixtures and was run with the real
Pi 1.7.0 binary's RPC against a local stand-in for a provider. It has not
run with a real model. The findings behind it are in
[Compatibility](compatibility.md).

AED starts `pi --mode rpc` with a new session ID (`--session-id`), or
`--session` to resume, and the user's own Pi configuration. It appends its
tool instructions to the system prompt and loads its own extension with
`-ne -e`, so no other extension runs in the process: an extension can
change the model or thinking level, and Pi itself asks for no approvals.
Pi's built-in MCP support is an extension too and is not loaded.

- **The extension.** AED's extension (`src/pi/aed.ts`) is part of the AED
  binary. At launch AED writes it to a file only the user can read, in a
  new directory only the user can enter, under `$XDG_RUNTIME_DIR` or the
  system's temporary directory, and removes both when the session closes.
  The extension reaches AED only through Pi's RPC extension UI subprotocol
  on the same pipes. It reports that it is loaded with a `setStatus`
  record, asks AED to answer `aed_status` and `aed_request_resources` with
  an `input` dialog that AED answers with a JSON value, and asks for tool
  approvals with a `confirm` dialog. AED refuses to start unless the
  extension reports itself loaded, for the requested session, with both
  tools active. AED cancels every other dialog.
- **Catalog.** Pi reports thinking levels only for its current model. AED
  reads the catalog from a second Pi process with an unsaved session
  (`--no-session`), selecting each model there in turn, so the governed
  session's history records no catalog reads. A model Pi lists but will
  not select has no levels and cannot be a tier. Models are named by Pi's
  `provider/id`; an ID that only one provider offers also selects it.
- **Applying a target.** Pi handles commands concurrently and resets the
  thinking level when the model changes, so AED sends `set_model` and then
  `set_thinking_level`, each after the previous response, and then reads
  `get_state`. Only `get_state` confirms: Pi clamps an unsupported level
  without an error. AED then shows the level Pi applied and holds the
  request as refused until the deck moves on. Pi uses the settings from
  its next model request, also inside a running run. Pi reads model and
  level when a request starts, and a request starting between the two
  commands would run on the new model with the level Pi picks for the
  switch, which depends on the user's Pi settings. So the extension asks
  AED at the start of every model request, and AED answers once no change
  is in flight: a request that would fall in the gap waits until the
  whole target is confirmed. If AED does not answer within 15 seconds the
  request goes ahead, and its recorded level shows what it used.
- **Drift.** AED reads `get_state` again after every run, and whenever Pi
  reports a thinking level change that AED did not ask for.
- **Approvals.** The extension asks AED before every tool call except
  Pi's `read` and `ls` on paths that resolve, through symbolic links,
  inside the working directory; a path that does not resolve, such as a
  missing file or a dangling link, is asked about. `grep` and `find` are asked about too,
  since Pi may download a search tool for them. A decline, an abort, an
  extension error or a request outside a run blocks the call.
- **Instructions.** The extension adds AED's instructions to the system
  prompt of each run, so Pi's `--append-system-prompt` and the user's
  `APPEND_SYSTEM.md` remain Pi's own.
- **Interruption.** AED sends `abort`; Pi ends the run and settles any
  pending approval itself.
- **Observation.** Each assistant message records the `provider/model`
  and thinking level Pi used for it, and `responseModel` when the provider
  reported its own model name. AED shows the first as the served model
  and records the level, and flags either when it differs from the
  confirmed settings after the first
  response following a change, and shows the provider's name separately
  in the details view without comparing the two. Usage is kept as Pi
  reports it: `message.usage` for the latest response and
  `get_session_stats` `tokens` for the session, under Pi's field names.
  Pi reports provider failures as text without a code, so AED shows them
  unclassified and does not pause the deck for them. The version comes
  from the extension, which reads Pi's own `VERSION`.
- **Not offered.** Pi reports no account, plan or rate-limit details over
  RPC, and AED adds no transition notes to the agent's context.

## OpenCode (experimental)

OpenCode support is tested against protocol fixtures and was run with the
real OpenCode 2.4.1 server against a local stand-in for a provider. It has
not run with a real model. The findings behind it are in
[Compatibility](compatibility.md).

AED starts `opencode serve --stdio --hostname 127.0.0.1 --port 0` with a
password it generates for that launch. The server's stdio is AED's lease:
it prints its address when it is ready and exits when AED closes its
input. Everything else goes over the server's HTTP API on loopback:
requests, its event stream, and a WebSocket for AED's tools
(`src/opencode/http.rs`). Each request has one deadline for its whole
exchange, and settings changes are sent on a worker of their own, so
other requests cannot hold one up.

AED is not the server's only possible client. OpenCode removes the
password from the environment its tools inherit, but the server process
still holds it in its own environment, which other processes of the same
user, the agent's shell among them, can read. That is why AED treats
every model selection it did not ask for as foreign, counts it and
restores the deck's target, rather than assuming none can happen.

- **What the launch keeps.** The server reads the user's own OpenCode
  configuration, providers, sign-in, permission rules, MCP servers and
  instructions.
- **Plugins.** A plugin can change the model or the outgoing request, so
  AED adds one inline configuration document (`OPENCODE_CONFIG_CONTENT`,
  after any the user set) that denies every plugin (`plugin.use`) and turns
  automations off. OpenCode ranks inline policies below the user's and the
  project's own, and a policy there that allows a plugin wins over AED's
  deny. AED therefore does not rely on it: it waits until OpenCode has
  activated its plugins, reads the list OpenCode reports, and refuses to
  start while any plugin other than OpenCode's built-in ones is loaded. It
  reads the list again whenever OpenCode reports a plugin or configuration
  change, and closes the session if one has appeared. A separate
  configuration directory would also exclude plugins, but it would drop the
  user's providers and settings with them.
- **The session's own rules.** AED creates the session with permission
  rules of its own. OpenCode evaluates a session's rules after the agent's,
  the last matching rule decides, and a denial there also holds over saved
  approvals. They deny subagents, which run in another session on a model
  they may choose; the agent's question tool, which would wait for an
  answer AED has no place to ask; and the tool that moves a session to
  another directory, whose project configuration would outrank AED's
  plugin deny. They allow AED's two tools. OpenCode leaves wholly denied
  tools out of the agent's list. If the session moves anyway, for example
  through another client, AED closes it. AED reads the rules back
  with every read of the session and closes the session if they are gone.
  On resume AED sets them again before it confirms them.
- **Other model switches.** A command that names a model runs only when a
  client asks for that command; AED sends the operator's prompt as text,
  which OpenCode does not run as a command. Code Mode's access to
  OpenCode's own API is limited to local and development builds. OpenCode
  reports every model selection on a session (`session.model.selected`).
  One AED did not ask for is counted as an unguarded switch; AED reads the
  session and restores the deck's target. Events and replies travel on
  separate connections, so when such a selection arrives while a change of
  AED's is still being confirmed, AED reads the session again once that
  change completes instead of trusting a read that may predate it.
- **Agent awareness.** AED hosts an MCP server named `aed` on OpenCode's
  experimental client MCP WebSocket, with the tools `status` and
  `request_resources`. OpenCode offers them to the agent as `aed_status`
  and `aed_request_resources` inside its Code Mode `execute` tool, and adds
  AED's instructions from the server's `instructions`. OpenCode does not
  list such a server among its MCP servers; it asks for the tool list when
  it connects, and AED does not start until it has. A call naming another
  session is refused. If the connection closes, AED closes the session.
- **Catalog.** AED reads `/api/model` once OpenCode has activated its
  plugins, which contribute its providers; OpenCode's own CLI waits the
  same way. Models are named `provider/id`, and their effort levels are the
  variants OpenCode lists, in its order. A model without variants cannot
  be a tier. The default model is OpenCode's `/api/model/default`.
- **Applying a target.** One request (`POST /api/session/{id}/model`)
  carries model and variant, so no model request can start between them.
  Only a read of the session then confirms: a read that differs from the
  request is shown as what OpenCode applied and the request is held as
  refused until the deck moves on, as is one OpenCode rejects. OpenCode
  takes the session's model and variant at its next model request, also
  inside a running turn. AED reads the session again after every turn.
- **Approvals.** A tool permission that asks (`permission.asked`) reaches
  AED's approval with OpenCode's action name and resources. AED answers
  `once`, or `reject` with a short message: OpenCode ends the turn on a
  rejection without one, and with one the agent reads it and continues.
  Forms, such as an MCP server's elicitation, are cancelled.
- **Turns.** OpenCode's own events say when a turn starts and ends, and
  AED follows them rather than its own requests. Background work, such as
  a shell or a Code Mode job finishing, can wake the session into a turn
  nobody prompted. AED shows that turn, its output and approvals like the
  operator's, Esc interrupts it, and the deck drains for it; if the deck
  is exhausted, AED interrupts it at once, as it would refuse a prompt.
- **Interruption.** AED asks OpenCode to interrupt the session; OpenCode
  ends the turn with `session.execution.interrupted` and settles pending
  approvals itself.
- **Closing.** OpenCode records a turn in flight. Its background
  service (`opencode serve --service`, which the desktop app and a plain
  `opencode` can start) resumes such a turn when it next starts, outside
  any deck; the private server AED runs does not. A user interrupt
  releases the record. So whenever AED closes in order, it first
  interrupts the session and waits up to three seconds for OpenCode to
  settle before it ends the server's lease: when the operator quits or
  presses Ctrl+C, on SIGINT, SIGTERM or SIGHUP, when the terminal hangs
  up, and when the session ends on an error. An abrupt end cannot: SIGKILL,
  a crash, a power loss, the backstop that ends AED three seconds after
  a signal it could not act on, or closing a Windows console window. A
  turn cut off that way can resume under OpenCode's service, as an
  offline check showed for SIGKILL; AED does not clear it afterwards.
- **Observation.** Each step reports the model and variant OpenCode
  selected for it (`session.step.started`). AED shows them as observed
  and flags a difference from the confirmed settings after the first step
  following a change. They are OpenCode's selection, not the provider's
  execution: in an offline check a plugin changed the outgoing effort
  while the step kept the selected variant, and the provider's own model
  name was not in the stream. Usage is kept under OpenCode's names:
  `session.step.ended` `tokens` for the latest step and
  `session.usage.updated` `tokens` for the session, with the nested cache
  counts as `cache.read` and `cache.write`. The version comes from
  `/api/info`.
- **Requests outside the deck.** AED names a new session, so OpenCode
  makes no title request on another model. Compaction uses the session's
  model unless the user configured a compaction agent with its own.
  OpenCode's image and video tools call models of their own; they ask
  under the user's permission rules and are not governed by the deck.
- **Not offered.** Account, plan and rate-limit details, and transition
  notes to the agent.

## Copilot CLI (experimental)

Copilot CLI support is tested against protocol fixtures and was run with
the real Copilot CLI 1.0.119 against a local stand-in for a provider,
without a sign-in. It has not run with a real model. The findings behind
it are in [Compatibility](compatibility.md).

AED starts `copilot --headless --no-auto-update --stdio` and speaks
Copilot's JSON-RPC protocol on its pipes, each message after a
`Content-Length` header, as the Copilot SDK does. It is the server's only
client. Copilot marks this protocol experimental and the CLI's source is
not published; AED pins its method and field names to the SDK's generated
types for the same CLI version. `connect` reports Copilot's version.

- **What the launch keeps.** Copilot's own sign-in (its login or the
  user's `gh` login) and settings in the selected `COPILOT_HOME`, and the
  custom instructions Copilot loads by default, such as `AGENTS.md`. AED
  never reads or passes credentials. AED leaves configuration discovery
  and extensions off, as the SDK does by default: an extension could
  switch the model and would report the switch as the SDK's own. So the
  user's MCP servers, plugins, hooks and custom agents are not loaded.
  AED also disables Copilot's built-in GitHub MCP server
  (`github-mcp-server`), which a signed-in session would start; its tools
  would not pass the tool allowlist below either. Whether a signed-in
  Copilot honours the disable has not been seen, since no check signed in.
  Copilot's headless server takes BYOK providers only from its client and
  resolves `providers.json` only for its own terminal interface, so
  models added there are not available.
- **Catalog.** `models.list` lists the models the signed-in user may use,
  with `supportedReasoningEfforts` in Copilot's order. It needs a sign-in;
  without one AED stops with Copilot's reason. A model without efforts
  cannot be a tier, and one the user's policy disables is left out.
  Copilot accepted an effort no model lists, and a model it does not
  know, without an error, so AED checks every tier against the catalog
  itself. Without `--tiers`, AED creates the session without a model and
  takes the one Copilot selected.
- **The session.** AED creates it with an ID of its own and with a tool
  allowlist (`tools.availableTools`): the built-in tools AED accepts (the
  shell, files, search, fetching a URL, Copilot's documentation, its to-do
  list, skills and the session database) and AED's own two. A tool
  Copilot adds in a later version stays out until it is reviewed, so the
  list fails closed; left out today are delegation, scheduling, plan
  mode, questions, tool search and the background helpers' inbox. The
  delegation tools are also excluded by name (`task`, `read_agent`,
  `write_agent`, `list_agents`, `run_dynamic_workflow`,
  `dynamic_workflows_manage`), and no built-in subagents run
  (`includedBuiltinAgents: []`). AED's instructions are appended to
  Copilot's system message, every permission request goes to AED, and no
  questions, elicitations or mode switches are asked of a user. Before it
  governs, AED has Copilot build the session's tool list and reads it
  back (`session.tools.getCurrentMetadata`): it refuses to start if a
  tool outside its list is offered or one of its own is missing, and
  reads it again whenever Copilot reports that the tools changed. A
  subagent that starts anyway closes the session.
- **Applying a target.** Copilot queues a model switch behind a running
  turn and applies it when the turn ends, and applies an effort change
  from its next model call. AED therefore changes the model only between
  turns: it widens the session's model allowlist (`allowedModels`) to the
  current and the target model, sends `session.model.switchTo` with model
  and effort, waits for Copilot's `session.model_change` reporting that
  target and only then reads `session.model.getCurrent`, and narrows the
  allowlist to the model the read shows. The switch request answers
  `applied` also for a switch Copilot has only queued, so AED never takes
  the answer as confirmation; an answer with another status, such as
  `confirmation_required`, is a refusal. A switch Copilot queues anyway,
  as when a turn it started itself is running, is dropped if that turn is
  interrupted, and Copilot reports no change for it; when such a turn
  ends without the change, AED reads the session and asks again. An
  effort change goes out with `session.model.setReasoningEffort`, also
  inside a running turn, and the read confirms it: Copilot reports no
  `session.model_change` for an effort the session already had. A read
  that differs from the request is shown as what Copilot applied and the
  request is held as refused until the deck moves on, as is one Copilot
  rejects, unless a change from elsewhere arrived meanwhile, which is
  restored instead. A prompt waits until the whole target is confirmed.
  AED reads the session again after every turn. The switch that brings a
  new or resumed session to the deck's target happens before any turn,
  must apply at once and is confirmed by the read.
- **Other model switches.** The allowlist holds the session to the deck's
  model: Copilot refused a switch to another model while it was in place.
  `/model` and other commands in a prompt are sent as text, which Copilot
  did not run. Copilot has no hook to refuse a switch before it happens,
  so AED counts every `session.model_change` it did not ask for, reads the
  session and restores the deck's target. Only a report with the source
  `sdk` can be AED's own, and only the one report of each change AED
  makes: an extension's change would also say `sdk`, so a second report
  during AED's change counts as foreign. An effort change from elsewhere
  is undone within the running turn.
- **Agent awareness.** `aed_status` and `aed_request_resources` are
  external tools of the session; Copilot asks AED to run them
  (`external_tool.requested`) and AED answers with
  `session.tools.handlePendingToolCall`. A request for any other tool is
  answered with an error.
- **Approvals.** A tool permission request (`permission.requested`)
  reaches AED's approval with Copilot's kind and command or path. AED
  answers `approve-once`, or `reject` with a short message, which the
  agent reads before it continues. Requests Copilot settles itself, as on
  an interrupt, are withdrawn.
- **Turns.** A turn runs from the prompt (`session.send`) until Copilot
  reports `session.idle`. Copilot's own `assistant.turn_start` marks each
  model call within it. A turn Copilot starts by itself, for example when
  background work finishes, is shown and governed like the operator's; if
  the deck is exhausted, AED interrupts it.
- **Interruption.** AED sends `session.abort`; Copilot settles pending
  permission requests and reports `session.idle` with `aborted`.
- **Closing.** When AED closes in order it interrupts a running turn
  (`session.abort`) and waits up to three seconds for the main session
  to become idle. It then asks the server to shut down
  (`runtime.shutdown`) and closes the server's input. The bounded wait
  applies to keyboard exit, terminal hang-up, and SIGTERM.
- **Observation.** Each model call reports `assistant.usage` with the
  model and `reasoningEffort` Copilot used, the provider's own model name
  (`responseModel`) and token counts. For the agent's own calls
  (`interactionType` `conversation-agent`, no subagent), AED shows the
  model and effort as observed and flags a difference from the confirmed
  settings after the first call following a change, and shows the
  provider's model name in the details view without comparing it. A
  provider's model is named `provider/id` in the session and `id` in the
  call; AED compares them as such. Usage is kept under Copilot's names:
  the call's token counts (`inputTokens`, `outputTokens`,
  `cacheReadTokens`, and so on). That is Copilot's record, not the
  provider's execution.
- **Requests outside the deck.** Copilot runs background helpers under
  server-side feature flags, such as context sidekicks on small models it
  names itself, and compacts a long conversation in the background. AED
  found no session option for the sidekicks. `infiniteSessions` with
  `enabled: false` would stop background compaction, but also Copilot's
  own handling of a full context window in a long session, so AED leaves
  it as the user has it. Calls that report an `interactionType` other than
  the agent's (`conversation-background`, `conversation-compaction` and
  the like) or an agent ID of their own are counted, the latest is shown
  in the details view, and none is taken as the agent's observation. A
  `subagent.started` event closes the session instead, whoever started
  the subagent: the SDK's types and an offline run do not show whether
  Copilot's own helpers announce themselves that way, and if they do, AED
  stops rather than let a subagent run. The rubber-duck critic is defined
  among Copilot's built-in agents, which `includedBuiltinAgents: []`
  turns off.
- **Not offered.** Account, plan and quota details, and transition notes
  to the agent.

## Host problems and shutdown

Claude Code and Codex report provider and account problems in their own terms: Claude
Code with an `error` kind on a response and `api_retry` while it retries,
Codex with an `error` notification carrying `codexErrorInfo` and
`willRetry`. AED shows the host's code with a plain grouping (usage limit,
rate limit, overloaded, sign-in, billing, context window, connection,
provider error, model unavailable). Pi reports a failed response or a
retry with its message text only, so AED shows that text unclassified.
OpenCode reports a failed step or turn with its own error type, such as
`provider.rate-limit`, and a retry with `session.retry.scheduled`; AED
groups the types it knows and shows the rest as host errors.
Copilot CLI reports a problem with `session.error`, an `errorType` such as
`rate_limit` or `authentication` and often an `errorCode`; AED shows the
code, or the type when there is none, grouped the same way.
Claude defers automatic settings
changes during a provider block. When work can resume, AED takes the
current deck target. The operator can retry a failed turn with a new
submission. Fuel and spring tension still release in real time, and a
surplus can promote the target while the provider is unavailable.

A failed Codex turn can also carry its
own structured error. On startup AED uses `account/read` without refreshing
tokens to detect missing required sign-in. An explicit sign-out blocks
new turns, even if a previous turn still has output to deliver. A
notification for the original authentication kind can clear sign-out.
If the host reports a change from ChatGPT to API-key authentication or
vice versa, AED requires reopening the native environment.

The **F3** details view displays the native provider and account metadata
when reported. Codex uses `account/rateLimits/read` on demand and keeps
per-bucket updates from `account/rateLimits/updated`. Claude displays
`rate_limit_event` notifications and can request the subscription
windows from `get_usage` when the host supports it. The display uses
the latest reported values. Reset timestamps and usage percentages
give context. Turn outcomes and explicit authentication updates
determine when work can proceed. Plan labels and quota windows stay in
memory for the view. The session file retains only the native routing
information needed for resume.

The host speaks over two stdio pipes. AED's outer terminal is a separate
connection. AED checks the direct host process independently of protocol
EOF, which a descendant may delay by retaining a descriptor. During
shutdown AED closes the input stream and drains final output, then on
Unix signals the process group it created and cancels any remaining
protocol I/O. The group leader stays unreaped through group cleanup so
its PID cannot be reused during signalling. A tool that detaches into a
different process group is outside that group cleanup.

The session record and the event log are written by background threads,
so a durable write that waits on the filesystem does not stop the
instrument or its input. A newer record replaces one still waiting to be
written. The record is written to a temporary file, synced to disk and
renamed over the old one, so a crash leaves the previous record whole.
When a save fails, the session says so and keeps trying every few
seconds; it says so again once saving works.

Event log lines are written in order but not synced, so they survive AED
exiting or being killed, not a power loss. If the disk falls so far
behind that about 20,000 lines are waiting, further lines are dropped and
a `log_gap` line records how many, where they were; `scripts/trace.py`
reports such a log as incomplete.

When the session closes, AED queues the final record and starts native
host shutdown while the record is being written. The record and log
share a ten-second deadline from the start of shutdown. If the final
record could not be written in that time, or its
write failed, AED says so after restoring the terminal, and the saved
deck may be older than the one on screen. A record still being written
keeps the session's lock until AED exits, so another AED cannot open the
session underneath it. A log that lost lines is reported the same way,
and one that could not be finished ends AED with an error.

The event log writes a line when the session's state changes, and a
`charge` line whenever the charge has moved a point since the last line,
so charge read from the log is within a point of the deck's.
A current event log writes `session_end` and its exit code after terminal
and host cleanup. Its elapsed timestamp is when deck advancement ended.
A completed native turn leaves the session open for another prompt.

A managed host is a session of its own, even when AED is started from
inside a terminal pane or another agent. AED removes identities it
inherited from them: Herdr's pane, tab, workspace and socket identifiers,
the Codex thread identifier, and the session lineage Claude Code gives
the commands it runs. That lineage includes the parent session ID, its
effort level, its trace context and the socket and token for messaging
it; Claude Code clears the same set itself before starting an independent
process. AED also removes the session details Pi gives the commands its
bash tool runs (`PI_SESSION_ID`, `PI_SESSION_FILE`, `PI_PROVIDER`,
`PI_MODEL` and `PI_REASONING_LEVEL`), which Pi replaces itself for its
own, and the session ID OpenCode gives the commands its shell tool runs
(`OPENCODE_SESSION_ID`). Terminal capabilities, native configuration, authentication,
providers, proxies and general execution settings are inherited. Catalog
discovery, Pi's catalog process and Claude forks use the same launch
boundary.

## Continuity

Each host keeps the conversation in its own session storage. After a
session's first turn, AED records its native ID, working directory,
native configuration location, tiers, timing, the exact deck position
and the instrument with its stored supply
(fuel and unlit logs, or a wound spring) in
`$XDG_STATE_HOME/aed/sessions/<host>-<id>.json`. The record is rewritten
atomically as it changes.

`--resume` restores the deck and the instrument, so resuming never refills
either. Deck and instrument time do not pass while AED is closed, and a
critical state resumes with the seconds it had left. Explicitly choosing a
different instrument on resume clears the previous instrument's stored
supply. Timing stays as recorded. So do the tiers, unless you pass
`--tiers` or `--preset` to choose a replacement; a preset's instrument
applies only to a new session. The deck keeps its charge and stays on
the current model if it appears in the replacement. Otherwise it uses the
same tier position, or the last tier if the policy is shorter. AED
recomputes effort for the selected tier. Use this to recover when a
recorded model disappears or the provider refuses an advertised model.

**F5** switches the instrument within a session, in the order pump,
stove, clockwork, flywheel, accumulator, pendulum. The deck, its charge, tier, effort, grace
countdown and any pending host change are unaffected. Stored supply
belongs to its mechanism: unlit and burning logs, a wound spring, a charged tank, a
spinning rotor or a swinging pendulum is lost, and the next instrument starts empty, so
switching never adds charge. When something is stored, the first press
names what would be lost and a second press within three seconds
switches. A controller pane can switch too.

Resume uses the original working directory and native configuration
location. `--host-home` sets `CLAUDE_CONFIG_DIR`, `CODEX_HOME`,
`PI_CODING_AGENT_DIR`, `OPENCODE_CONFIG_DIR` or `COPILOT_HOME` in the child process. AED also checks the reported provider and, for Codex, the
authentication kind when available. Account identity within the same
native environment remains under the host's control. Older records
acquire this metadata on their next save. Select an older record
explicitly by ID when its native home is unrecorded.

On Unix the governing process holds an exclusive file lock beside the
record. The operating system releases it when that process exits. AED
holds it until the host has shut down.

`aed sessions` lists qualified `HOST:ID` selectors, native homes and open
status. Pass a selector to `aed watch` or to `aed run HOST --resume`.
Without a selector, `watch` prefers the one open session in this
directory and native environments, then the most recently saved session
if none is open. It asks for a selector when several are open.

The observer reads the exact selected record and its lock. `--json`
writes one line per change and `--once` returns a single snapshot. The
interactive instrument view in the owning AED is available with
`--instrument-only` or **F4**.

## Operating from another pane

`aed control [HOST:ID]` operates an open session's instrument from
another terminal. The owning AED keeps the only deck, instrument and host
connection.

An open session and a resumable one are different things. AED knows the
native session or thread it runs from launch: Claude Code's session ID is
chosen by AED, and Codex starts its thread before the first prompt. From
then on AED holds that session's lock and listens on a local endpoint.
On Unix it uses a socket in `$XDG_RUNTIME_DIR/aed`, beside the session
records, or in a private temporary directory if socket paths are too long.
Owner and controller reject socket directories another user owns or can
enter. On Windows it uses a named pipe restricted to the owning user
and local connections. The controller finds it through the locked session
file and verifies the pipe's server process ID.

`aed sessions` lists open instances alongside the recorded sessions. AED
writes a resumable record once the host has something to resume. Closing
without a turn removes the endpoint and lock and leaves no record.

A connection first receives a short description with the host,
session, working directory, native environment, whether the session is
recorded yet and whether a controller is already attached. Without a
selector, `aed control` reads the description of every open session and
chooses the one started in this directory with the default native
environment; with several, it lists them. `HOST:ID` connects directly,
and a bare ID selects among open sessions.

After pairing, the controller sends its terminal size, its presentation
preferences (gauge orientation, fill and motion) and its instrument
input. The owner applies that input to the same instrument at the
controller's own input spacing and renders the focused view at the
controller's size; the controller draws those lines in its own palette.
A click carries the size and the control layout of the frame it was
aimed at, and the owner ignores one aimed at a layout it has since
replaced, such as after the instrument changes at the same size. Frames are skipped,
never input, when the controller reads slowly. The event log counts
remote actions in `strokes` and again in `remote_strokes`, and names
each kind of action per pane in `operations`: strokes, logs, winds,
spins, swipes, brakes, damper moves, switches and refused actions.
`scripts/trace.py` reports them separately, because a stroke, a swipe
and a switch are not the same effort.

While a controller is attached, the owning pane shows the conversation
under a one-line deck status; **Tab** brings the instrument back. If the
owning AED closes, the controller waits for the session to reopen, for
example with `aed run HOST --resume ID`, and pairs again.

Remote input reaches the instrument only: strokes, logs, winding,
dragging, the damper, the gauge fill and switching the instrument, which
discards what the current one stores. A controller maps its own keys to
actions with its own bindings and sends the action; the owner accepts
only instrument actions, whatever key produced them, and draws that
pane's hints in that pane's keys. Prompts, approvals,
interruption and closing the session stay on the owning terminal. A
pending approval is shown in the controller but decided in the owning
pane. When the controller leaves or loses focus, a drag or held key ends.

The managed agent runs as the same operating system user and could reach
the socket through its shell. Every connection therefore has to enter a
six-digit code that the owning pane shows for it. A code is created only
when a connection asks to pair, so reading descriptions shows none. A
code that arrives within 1.5 seconds of being shown counts as wrong,
because it was not read in the owning pane; the controller holds a code
typed that quickly until it can be sent. A wrong code closes the
connection, and the socket then refuses connections for one second,
doubling with each further wrong code up to about a minute, so codes
cannot be guessed at speed without a stream of new codes appearing in
the owning pane. One controller is connected at a time; a connection
that has only read the description gives way to a new one. A connection that has
not asked to pair within ten seconds, or a pairing left unfinished for
90, is closed, and the owner accepts at most four connections per pass of
its loop. Pairing shows that someone could read the owning pane.
It is not an operating-system boundary. A process that can read or type
into that pane, for example through a terminal multiplexer, or that can
inspect AED's memory, has the operator's authority too.

## Moving between native and managed work

Close the source Claude Code process, then run
`aed run claude --fork-native SESSION` in its directory and native
environment to carry history into a new managed session. The fork has its
own native ID and a fresh deck. Claude's AED tools, hooks and instructions
are launch-scoped. A later native reopen has native controls, and the
existing transcript may still mention AED.

Codex persists its dynamic tools with the thread. The installed App Server
can resume or fork existing threads, but neither request exposes a
dynamic-tool override. An ordinary Codex thread therefore needs a fresh
managed thread to gain AED's tools. To leave a managed Codex thread, carry
a handoff summary into a fresh native thread so stale AED tools are absent.

Pi keeps a managed session in its own session file. AED's extension and
instructions are launch-scoped: the same session opened with `pi` runs
with the user's own extensions and without AED's tools or approvals, and
its transcript may still mention AED.

OpenCode keeps a managed session in its own storage. AED's tools,
plugin policy and instructions are launch-scoped, while the session's
permission rules are stored with it: the same session opened with
`opencode` keeps denying subagents, questions and moves until they are
changed there, and runs with the user's plugins and without AED's tools.
Because AED interrupts a running turn before it closes, reopening the
session, with AED or with `opencode`, does not continue a turn on its
own.

Copilot CLI keeps a managed session in its own session state under
`COPILOT_HOME`. AED's tools, instructions, tool exclusions, subagent
setting and model allowlist are launch-scoped: Copilot keeps none of
them across a restart, so AED sends them again on resume, and the same
session opened with `copilot --resume` runs with the user's own tools,
agents and models and without AED's tools or approvals. Copilot restored
a resumed session's model and effort.

AED starts and owns its protocol child. Native CLI attachment and App
Server thread subscriptions do not transfer a running process into that
ownership model.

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

Claude Code's `PreModelSwitch` reports an estimate for re-caching the
context. In the recorded run, an effort change reused cached input and
some switches back to a previously used model reused its cache. Writes
varied across those switches. See [Compatibility](compatibility.md) for
the measurements.

With a full tier, uninterrupted work, zero supply and default timing,
drain and grace take 100 seconds. Initial or restored partial charge,
recovery, promotion, clock changes during idle or provider blocks and
explicit policy changes can alter the intervals between transitions.
AED uses the resource rules without an additional switching cooldown.
