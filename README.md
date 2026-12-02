<div align="center">

<img src="docs/assets/mark.png" alt="" width="96" height="96">

# Agent Effort Deck

**An interactive terminal instrument for governing AI agent models and
reasoning effort.**

</div>

A coding agent works on a real task while you keep its deck charged:
stroke a pump, feed a stove, wind a clockwork, spin up a flywheel,
charge an accumulator or time pushes to a pendulum. While the charge holds, the agent stays on the
first model of the deck you chose, at its highest effort. As the charge
runs down, the deck lowers the effort and then moves the agent to the
next model on your list. AED sets these through the agent's own
interface, so your interaction changes what the agent actually runs on.

![The pump in the credential-free demo: charge drains to critical, the operator recovers it once, then lets Opus downgrade to Sonnet and pumps it straight back up.](docs/pump.gif)

> **Status: unreleased (0.1.0), developed in the open.** There is no
> release or package yet; build from a checkout.
> - **Linux and WSL2:** real sessions observed with Claude Code
>   2.1.330–2.1.333 and Codex CLI 0.172.0.
> - **Windows:** terminal tests pass natively. A real Codex 0.146 session
>   started and confirmed its settings before the account's usage limit
>   ended its first turn; a completed Windows turn is still to be seen.
> - **macOS:** Apple silicon and Intel pass the full terminal test suite
>   in CI; not yet operated by hand or with a real agent.
> - **Pi and OpenCode are experimental:** each is tested with protocol
>   fixtures and its real binary (Pi 1.7.0, OpenCode 2.4.1) against a local
>   stand-in provider, never with a real model.
> - **GitHub Copilot CLI is experimental:** tested with protocol fixtures
>   and the real Copilot CLI 1.0.119 against a local stand-in provider,
>   never signed in or with a real model.
>
> [Compatibility](docs/compatibility.md) separates what is tested, what was
> observed with real agents, and what the hosts do not let AED observe.

## Try it

Building needs Rust 1.88 or later.

```sh
git clone https://github.com/swarea/agent-effort-deck
cd agent-effort-deck
cargo install --locked --path .
aed
```

The demo needs no account or agent. **Space** operates the instrument,
**F5** switches mechanisms, and **Q** quits. Start directly on one with
`aed demo --instrument stove`, or choose `clockwork`, `flywheel`,
`accumulator` or `pendulum`. When it closes, the demo prints how long the deck held
each model and effort and how many actions you made, so trying the same
settings with two instruments compares your own operation of them.
`aed demo --initial 10 --cycle 15 --grace 5` reaches the critical state
quickly. `aed --help` lists every option. To remove AED, run
`cargo uninstall agent-effort-deck`.

### Try storing charge for later

Start with `aed demo --instrument accumulator --initial 45 --cycle 60 --grace 8`.
Make several spacebar strokes with the valve shut. Watch the tank fill
while the deck keeps draining. At **CRITICAL**, press **D** to open the
valve and see whether the stored supply can recover the deck before it
downgrades. Shut the valve as soon as you recover to hold the remainder.
Repeat with Pump using the same starting charge and timing to feel the
difference between immediate supply and deciding when to release it.

## Instruments

The instruments differ in how you operate them, not only in how they
look. Where the pane has room, each draws its working parts from its
real state: the piston and the pace of strokes, logs and flames, the
mainspring and its swinging balance, the rotor turning at its speed. A
wide pane draws them at twice the size beside the gauge.
`--mechanism text` describes them in one line instead.

- **Pump.** Each stroke supplies six points at once, as much as its
  chamber has refilled: it refills in 0.4 seconds, so pumping faster than
  that adds nothing. Keeping a working agent charged takes about a stroke
  every five seconds: short, attentive operation. Where the terminal
  reports key releases, or with the mouse, the handle stays down until you
  let go.
- **Stove.** A log holds 35 points, catches after three seconds in a cold
  firebox or one second on a fire that is still burning, and burns down,
  strongest at first. A fire that has burned down shows as embers for a
  while: a log laid on them still catches in a second. The firebox holds three logs, and the line
  under the gauge shows the fuel left in it. **D** opens the damper: the
  fire burns twice as hot for half as long, which helps out of a critical
  moment and wastes fuel otherwise. A log about every half minute keeps an
  agent charged: longer, more relaxed operation that you plan ahead.

![The stove in the demo: three logs catch, a fourth is refused, and the open damper burns the remaining fuel fast to raise the deck.](docs/stove.gif)

- **Clockwork.** Hold **Space**, or drag across the control with the
  mouse, to wind the key one ratchet turn at a time. A tighter spring takes
  less per turn. A governor lets it out at a steady 90% of the working
  drain rate, so a wound clockwork slows the decline rather than refilling
  the gauge; the spring line shows what is stored and how long it runs.
  Winding about once a minute keeps it going. While the agent works, the
  governor cannot outrun the drain, so a spring wound only at the last
  moment does not lift a critical deck; while the agent waits for a
  prompt, it refills the deck. Wind before the charge runs out.

![The clockwork in the demo: two held winds fill the spring with smaller gains each time, and the governor slows the deck's decline.](docs/clockwork.gif)

- **Flywheel.** Tap **Space** to build speed, or swipe right along the
  drive. The drive turns the rotor through a freewheel, so only a swipe
  faster than the rim adds speed; a slower one slips. Drag left to brake.
  Each tap adds the same speed,
  but the rotor's stored charge grows with the square of its speed, so a
  tap is worth more the faster the rotor already turns: about one point
  from rest and nine at high speed. Above about 58% speed it generates
  more than the working drain; as it coasts, its output falls. Keeping
  it spinning with a tap every several seconds is cheap, while spinning
  it up again from rest takes a burst.

![Flywheel recorded in a terminal. Taps build speed, the generator runs above working drain, and the rotor coasts.](docs/flywheel.gif)

- **Accumulator.** Each stroke pumps ten points into a tank that holds
  120, and nothing reaches the deck until you open the valve with **D**.
  Open, the tank discharges fastest while it is full: a full tank delivers
  most of its charge within half a minute. Shut, it keeps its charge as a
  reserve, losing a little to a slow leak. It is the instrument for
  choosing *when* the agent gets more: charge it while things are quiet,
  then open the valve when the work needs a stronger tier.
- **Pendulum.** Each press pushes the bob the same way, so what a push
  does depends on when it lands: as the bob swings away through the
  bottom it adds the most, at the end of a swing very little, and against
  the swing it takes energy out. The swing keeps a two-second period at
  any width, dies away slowly, and above about two thirds of its width
  generates more than the working drain. The readout and the arrow on the
  control show what a push would do at that moment. It is the instrument
  of timing rather than effort: a few well-placed pushes keep it going,
  and pushing at the wrong moment brakes it.

![The pendulum in the demo: seven pushes, each two seconds apart and so each at the same point of the swing, widen it until it outpaces the drain; between pushes the readout turns to what a mistimed push would cost.](docs/pendulum.gif)

## Govern a real agent

AED starts the agent's own CLI with your existing sign-in and settings,
asks it for the model and effort the deck targets, and shows what the host
confirmed. Within that session, model switches AED did not make are
refused or reported.

![A real Claude Code session under AED: the deck runs out during the turn, and after its grace period the target moves from Sonnet to Haiku. Claude Code confirms Haiku a fifth of a second later, while the response already in progress is still reported as served by Sonnet.](docs/live.gif)

```sh
aed run claude                         # use the current native model
aed run claude --tiers sonnet,haiku --instrument stove
aed run codex --tiers MODEL,MODEL       # IDs from aed models codex
aed run pi --tiers PROVIDER/MODEL,...  # experimental; IDs from aed models pi
aed run opencode --tiers PROVIDER/MODEL,...  # experimental; aed models opencode
aed run copilot --tiers MODEL,MODEL     # experimental; IDs from aed models copilot
aed sessions                           # resumable managed sessions
aed run claude --resume                # latest in this directory and native home
aed run claude --fork-native SESSION   # carry a closed conversation into a new deck
aed watch claude:SESSION               # follow it read-only from another pane
aed control claude:SESSION             # operate its instrument from another pane
```

Press **Enter** to write and send a prompt. **Alt+Enter** inserts a line
break. Use the arrow keys to edit and **Esc** to leave the composer with
your draft. **Tab** shows the response, **F2** works the instrument while
you type, **Y** or **N** answers a tool approval, and **Ctrl+C** closes
the session. **Alt+↑** and **Alt+↓** recall prompts within the current
process. Outside the composer, **Esc** interrupts the agent.

The conversation keeps earlier turns above the current one, dimmed, and
shows a line for each command, edit or tool the agent starts; fenced code
is set off with a bar. When you scroll back, the last row says how much
newer output is below.

**F4** toggles an instrument-focused view with the current host status.
**F5** switches to the next instrument, keeping the deck as it is; what
the current instrument stores is lost, so it asks first when there is
something to lose.
To keep the conversation in one pane and the instrument in another, run
`aed control` in a second pane, before or after the first prompt, and
enter the code the session pane shows. The second pane works the same
instrument and shows its gauge, while prompts and approvals stay with the
session pane, which then follows the conversation.
[How the second pane is paired](docs/how-it-works.md#operating-from-another-pane)

**Tab** opens the conversation. **F3** opens provider details, including
reported subscription or account rate-limit windows when available.
Those windows are separate from AED charge.

`--compact` keeps the gauge horizontal. `--monochrome` uses your
terminal's foreground color, as does `NO_COLOR`. You can also disable
animation with `--reduced-motion` or mouse reporting with `--no-mouse`.
[40×16 compact Stove](docs/compact.gif) · [31×14 Stove with a separate damper control](docs/stove-narrow.gif)

| | Claude Code | Codex | Pi (experimental) | OpenCode (experimental) | Copilot CLI (experimental) |
| --- | --- | --- | --- | --- | --- |
| A new target applies from | the next model call, also inside a running turn | the next turn | the next model request, also inside a running run | the next model request, also inside a running turn | a model from the next turn; an effort from the next model call, also inside a running turn |
| AED confirms it through | the host's applied settings | the host's settings notification | the host's state, read after each change | the session, read after each change | the host's change event and a read of the session for a model switch during a session; the read for an effort, and for the switch that sets up a new or resumed session |
| Each response reports the model that served it | yes | only when the host reroutes | the model and thinking level Pi used, and the provider's model name when it reports one | the model and variant OpenCode selected for each step | the model and effort Copilot used for each call, and the provider's model name |
| Effort as executed by the backend | not observable | not observable | not observable | not observable | not observable |
| Model switches from other sources | refused | not offered to the agent | no other extension is loaded; settings are re-read after each run | no plugin but OpenCode's own is loaded and subagents are denied; a selection AED did not make is counted and undone | other models are outside the session's allowlist and delegation is removed; a change AED did not make is counted and undone |
| Resume with the same deck | yes | yes | yes | yes | yes |

`aed models claude`, `aed models codex`, `aed models pi`,
`aed models opencode` and `aed models copilot` list the advertised models
and effort levels; Pi's are its thinking levels and OpenCode's its
variants, and both name models `provider/id`. Copilot lists the models
your Copilot sign-in may use with their reasoning efforts; it needs that
sign-in to list them. Each host starts with one model from
the current native configuration. Choose an ordered list with `--tiers`
to add model transitions. One reported effort is sufficient for a tier.
AED requires the host to report at least one governable effort for the
model. A tier governs every level the host lists for its model, in the
host's order; `MODEL=LEVEL/LEVEL` governs only the levels you name,
lowest first, such as `--tiers opus=high/max,sonnet`. Use it when a
model offers levels you do not want, or when a provider's own variants,
such as ones defined in your OpenCode configuration, do not run from
least to most effort.

Use `--host-home DIRECTORY` with `run` or `models` to select an existing
native configuration directory for that invocation. AED also honors
`CLAUDE_CONFIG_DIR`, `CODEX_HOME`, Pi's `PI_CODING_AGENT_DIR`,
OpenCode's `OPENCODE_CONFIG_DIR` and Copilot's `COPILOT_HOME`. To
resume, select the same native home as before. If a provider refuses a saved tier, resume with
`--tiers` to replace it without refilling the deck. Codex uses your
native sandbox, approval, and reviewer settings.

## Save a deck policy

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
`aed choose opencode` or `aed choose copilot` opens an optional numbered catalog. Enter model numbers in the order you want to govern them.
`--save NAME` appends a new preset while retaining your existing
preferences. The selector shows what the host advertises; whether your
account can run a model is known only once the host accepts it.

`aed presets` lists the policies. Start one with
`aed run claude --preset standard`. A preset sets the tier order and,
with `instrument = "stove"`, the instrument a new session starts with.
You select the native environment separately with `--host-home`.
On resume, AED keeps the saved tiers unless you pass `--preset` or
`--tiers`. An alias is resolved against the current catalog when you
select a policy. Use a resolved ID when you want to pin a model.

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

## How the deck behaves

- Each model has its own full range and its own effort levels. Entering a
  model starts it at full charge.
- A full range drains in 90 seconds while the agent works and at a quarter
  of that rate while it waits on you (`--cycle`, `--idle-drain`). That
  pace suits a demonstration; for a long working session, set a slower
  one under `[deck]` in the configuration file. At ten minutes, a Pump
  stroke lasts about half a minute and a Stove log about three and a half.
  A resumed session keeps its own pace.
  A reported provider block such as a rate limit pauses drain and grace.
  Instrument input still works and affects only AED charge.
- At zero you have ten seconds to recover (`--grace`). Then the deck enters
  the next model. At the last one, new turns wait until you recharge.
- Charge supplied beyond full promotes the agent back up a tier: three pump
  strokes, or a well-fed stove.
- The agent can read the deck and ask you for resources. A request shows on
  the instrument and never adds charge. Claude Code also tells the agent
  when its tier changes or a critical period begins.

## What AED controls

AED governs the session it starts. It refuses model switches it did not
issue, keeps `/model`, `/effort` and similar commands out of the prompt,
removes the agent's delegation tools, and answers tool approvals. It is not
a sandbox: the agent's shell can still start other processes with your
credentials, and a session opened with the native CLI instead of AED runs
ungoverned. [How it works](docs/how-it-works.md) describes the boundary.

Pi has no approvals or model guard of its own, so a managed Pi session
loads AED's own extension and no other: your Pi extensions, including
Pi's built-in MCP support, are not loaded while AED governs it. The
extension asks you before every tool call except Pi's `read` and `ls`
inside the working directory. Your `APPEND_SYSTEM.md` still applies.

A managed OpenCode session runs on OpenCode's own server, started privately
for AED with your configuration, providers and sign-in. AED denies every
plugin but OpenCode's built-in ones and will not govern while one is
loaded; if a policy in your OpenCode configuration allows a plugin, AED
says which and stops. The session's own rules deny subagents, the
agent's questions and moving the session, and your permission rules
decide the rest: whatever asks reaches AED as a one-time approval.
Automations are off. AED interrupts a running turn before it closes, so
OpenCode does not resume it later on its own.

A managed Copilot CLI session runs on Copilot's own headless server,
started privately for AED with your Copilot sign-in. AED leaves Copilot's
configuration discovery and extensions off and disables Copilot's
built-in GitHub MCP server, so your Copilot MCP servers, plugins, hooks
and custom agents are not loaded, and Copilot's headless server does not
use models you added in `providers.json`. The agent gets only the
built-in tools AED accepts, such as the shell, files and search, and
AED's own; delegation, built-in subagents and any tool a later Copilot
adds stay out. The session holds an allowlist of the deck's current
model, and asks AED before each tool Copilot would ask about. Copilot's
own background model calls, such as context helpers and compaction, are
counted and shown as outside the deck.

`--events PATH` writes a local log of deck and host transitions with
per-call token counts, without prompts or replies. Session records live in
`$XDG_STATE_HOME/aed/sessions`. By default AED uses
`~/.local/state/aed/sessions` on Unix and
`%LOCALAPPDATA%\aed\sessions` on Windows.

## Develop and package

```sh
scripts/check.sh                       # format, lint, unit and terminal tests
scripts/package.sh --snapshot          # build for the Rust host target
scripts/package.sh --snapshot --target x86_64-unknown-linux-musl # static Linux
```

On native Windows, run `python scripts/package.py --snapshot` for a ZIP.
The packager builds from a clean committed tree, includes crate licences,
writes a SHA-256 file, and runs the unpacked binary outside the checkout
when its target can run locally.

[MIT license](LICENSE) · [Changelog](CHANGELOG.md)
