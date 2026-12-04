# Compatibility and evidence

Each claim below carries the strongest evidence it has reached.

| Level | Meaning |
| --- | --- |
| **Tested** | Deterministic unit tests, or a terminal test that drives AED in a pseudo-terminal against a fixture playing the host's protocol. No model runs. `scripts/check.sh` runs them all. |
| **Observed** | Seen in a live run with the real host CLI and a real model, recorded below with date and versions. One run shows that something happens, not how often or how well. |
| **Host-reported** | The host confirmed a configuration. That is not proof of what the provider executed. |
| **Not observable** | The host gives AED no signal for it. |
| **Not verified** | Neither tested nor observed. |
| **Checked** | The real host binary did it under AED with a local stand-in in place of a provider, so no model ran. Used for Pi, OpenCode and Copilot CLI. |

## Hosts

| Capability | Claude Code | Codex |
| --- | --- | --- |
| Catalog with per-model effort levels | Observed | Observed |
| Model and effort set in one host request | Observed | Observed (`thread/settings/update`) |
| Target applied from the next model call, inside a turn | Observed | Not offered; next turn, Observed |
| Configuration confirmed by the host | Host-reported | Host-reported |
| Model that served each response | Observed | Reroutes only, Tested |
| Effort executed by the backend | Not observable | Not observable |
| Conversation kept across a model change | Observed | Observed |
| Foreign model switch refused | Observed (`/model` denied) | Tested (no switching tool or command) |
| Delegation tools removed and checked | Tested | Tested, Observed |
| Effort drift restored after a turn | Tested | Not offered |
| `aed_status` and `aed_request_resources` | Observed | Observed |
| Transition note to the agent | Observed (tier change) | Not offered |
| One-time tool approvals | Observed | Observed (declined command), Tested |
| Resume with the same deck | Observed | Observed |
| Host usage kept under its native field names | Observed | Observed |
| Switch cost reported before a switch | Observed | Not offered |
| Provider and account problems shown with the host's code | Tested | Tested |
| Switches the guard did not see reported afterwards | Tested | Not offered |

Versions observed: Claude Code 2.1.330 and 2.1.333, Codex CLI 0.172.0 (and
0.146.0 on native Windows, up to its account limit). The
hosts' protocols are not formally versioned for this use, so a later
release can change them; AED stops with an error when an expected
confirmation is missing.

### Pi (experimental)

Pi has not run under AED with a real model, so no Pi claim is
**Observed**. **Checked** below means the real Pi binary did it under AED
with a local stand-in in place of the provider (see the dated entry).

| Capability | Pi 1.7.0 |
| --- | --- |
| Catalog with per-model thinking levels, read in an unsaved session | Tested, Checked |
| Model and thinking level set one command after the other, confirmed by `get_state` | Tested, Checked |
| A clamped level reported as applied by Pi, never as requested | Tested |
| Target applied from the next model request, inside a run | Tested, Checked |
| Configuration confirmed by the host | Host-reported |
| Model and thinking level Pi used for each response | Tested, Checked |
| Model name reported by the provider | Shown, not compared |
| Effort executed by the backend | Not observable |
| Only AED's extension loaded; startup refused without it | Tested, Checked |
| Drift re-read after a run | Tested, Checked |
| `aed_status` and `aed_request_resources` through the extension | Tested, Checked |
| Transition note to the agent | Not offered |
| Tool approvals through the extension | Tested, Checked |
| Interrupt with `abort` | Tested, Checked |
| Resume with the same deck | Tested, Checked |
| Host usage kept under its native field names | Tested, Checked |
| Provider problems shown with a host code | Not offered (Pi reports text only) |
| Account and rate-limit details | Not offered |

### OpenCode (experimental)

Live evidence covers effort changes within and between turns, one-time
shell approval, and resume on one Anthropic model. **Checked** below
refers to the real OpenCode server with a local stand-in provider.

| Capability | OpenCode 2.4.1 |
| --- | --- |
| Catalog with per-model variants, read once plugins are active | Observed |
| Model and variant set in one request, confirmed by a session read | Tested, Checked |
| A read that differs from the request reported as applied, never as requested | Tested |
| A rejected switch held as refused | Tested |
| Variant applied from the next model request, inside a turn | Observed |
| Model switch inside a turn | Tested, Checked |
| Variant changes between turns on an authenticated provider | Observed |
| Configuration confirmed by the host | Host-reported |
| Model and variant OpenCode selected for each step | Observed |
| Model name reported by the provider | Not observable |
| Effort executed by the backend | Not observable |
| Only OpenCode's built-in plugins loaded; startup refused otherwise | Tested, Checked |
| A plugin loaded during the session closes it | Tested |
| Subagents and questions denied by the session's own rules | Tested, Checked (not offered to the agent) |
| Moving the session denied; a moved session closed | Tested |
| Model selections AED did not make counted and undone, also when one races a confirming read | Tested |
| Turns OpenCode starts by itself shown, approved and interrupted when exhausted | Tested |
| A running turn interrupted before AED closes, so a later start does not resume it | Tested, Checked |
| `aed_status` and `aed_request_resources` over client MCP | Tested, Checked (through Code Mode) |
| Transition note to the agent | Not offered |
| One-time tool approvals | Observed |
| Interrupt | Tested, Checked |
| Resume with the same deck | Observed |
| Host usage kept under its native field names | Tested, Checked |
| Provider problems shown with the host's error type | Tested |
| Account and rate-limit details | Not offered |

### Copilot CLI (experimental)

Live evidence covers model and effort changes between turns with an existing
GitHub sign-in. **Checked** below refers to the real Copilot CLI with a
local stand-in provider through the relay described in the dated entry.
"Protocol only" means the real binary was driven directly.

| Capability | Copilot CLI 1.0.119 |
| --- | --- |
| Catalog with per-model reasoning efforts (`models.list`) | Observed |
| A tier whose model or effort the catalog does not list refused by AED | Tested |
| Model switch between turns, confirmed by `session.model_change` and a read | Observed |
| A switch answered `applied` not reported as confirmed before both | Tested |
| A switch answered with another status (`confirmation_required`) held as refused | Tested |
| A queued switch dropped with an interrupted turn read and asked for again | Tested; the drop Protocol only |
| An effort change Copilot reports no event for, confirmed by the read | Tested; no event Protocol only |
| A model switch that comes due inside a turn held until the turn ends | Tested, Checked |
| Effort applied from the next model call, inside a turn | Tested, Checked |
| Effort change between turns on an authenticated provider | Observed |
| Configuration confirmed by the host | Host-reported |
| Model and effort Copilot reported for each of the agent's calls | Observed |
| Model name reported by the provider | Shown, not compared |
| Effort executed by the backend | Not observable |
| Copilot's background calls counted outside the deck | Tested |
| Only accepted tool names in the native tool list | Observed |
| Delegation tools excluded and no built-in subagents selected | Tested, Checked |
| Built-in GitHub MCP server disabled | Sent, Checked as accepted; its effect needs a sign-in, Not verified |
| Another model refused while the allowlist holds | Protocol only |
| `/model` in a prompt not run as a command | Protocol only |
| Changes AED did not make counted and undone, also one reported during AED's own change | Tested |
| Turns Copilot starts by itself | Not verified |
| A running turn interrupted before AED closes (Ctrl+C) | Tested |
| External AED tools | `aed_status` Observed, `aed_request_resources` Tested and Checked |
| Transition note to the agent | Not offered |
| One-time tool approvals and declines | Tested, Checked |
| Interrupt with `session.abort` | Tested, Checked |
| Resume with the same deck | Tested, Checked |
| Host usage kept under its native field names | Tested, Checked |
| Provider problems shown with the host's error code | Tested |
| Account and quota details | Not offered |

## Terminals and platforms

| Environment | Status |
| --- | --- |
| Linux x86_64, WSL2 | Observed (interactive), Tested |
| Herdr panes | Observed: rendering, keyboard pumping in a 45-column pane, kitty keyboard protocol reported |
| Small panes (40×16 and below) | Tested in a pseudo-terminal capture |
| Terminals with the kitty keyboard protocol | Tested (repeat and release events) |
| Terminals without it | Tested (120 ms repeat heuristic, which covers macOS's default repeat rate) |
| Static Linux archive (`x86_64-unknown-linux-musl`) | Tested by `scripts/package.sh`: runs outside the checkout with an empty environment |
| Static Linux archive (`aarch64-unknown-linux-musl`) | Cross-built and packaged; not run |
| macOS ARM64 and x86_64 (macos-15 and macos-15-intel, CI) | Native pseudo-terminal fixtures and snapshot archive smoke tests passed in [the shutdown fix check](https://github.com/swarea/agent-effort-deck/actions/runs/46999743426). Interactive use and authenticated agent sessions remain unverified. |
| Windows ARM64 MSVC | Rust 1.88 cross-target check |
| Windows 11 x64, GNU build | Five native ConPTY fixtures passed. Covered the demo, a managed Codex fixture through an npm-style shim, process and controller lifecycle, and resume from a differently cased directory. Observed with the real Codex CLI 0.146.0 up to its account limit (see below). |
| Windows Server 2025 x64, MSVC (CI) | Native ConPTY fixtures and ZIP snapshot smoke test. |

### Terminal graphics

Drawn mechanisms use Braille and the classic quadrant blocks. The test
workstation had fonts for both. Fontconfig found no match for the
sampled sextant (U+1FB00) or octant (U+1CD00). Use `--mechanism text`
for a text readout.

A standalone Kitty graphics probe received acknowledgments for 72
rotor frames in Kitty 0.51.1 on WSLg and in Herdr, including a resize
in Herdr. The same capability query through tmux 3.4 inside Herdr
returned terminal attributes without a Kitty reply. AED's Python
recorder captures the character-cell renderer.
[Kitty graphics protocol](https://sw.kovidgoyal.net/kitty/graphics-protocol/)
| Operating from another pane (`aed control`) | Observed on Linux with Unix sockets. Tested on Windows with named-pipe discovery, pairing, strokes, detach and reconnect. |

The Unix hang-up fixtures close the pseudo-terminal master and require
AED to finish its event log and stop its native host. The OpenCode
fixture checks that the interrupt reaches the server and the turn settles.
Windows console-close, logoff, and shutdown events have an OS deadline.
The ConPTY fixtures verify keyboard exit and forced process-job cleanup.

On Windows each host is created suspended inside a job that AED itself
belongs to, then moved into a job of its own before its first thread
runs. A forced AED termination at any point therefore ends the host with
AED. The crash fixture exercises cleanup after the host has launched; 30
terminations at random moments during launch on Windows 11 left no host
running, a smoke check rather than proof of the short window.

Whether a held key in a particular outer terminal arrives as repeat events
through Herdr has not been checked by hand.

A terminal can deliver one write in two reads, and the input library
reports an escape byte that ends a read as the Esc key. AED holds such an
Esc for 50 ms. A paste whose start was split that way stays a paste, an
Alt combination keeps its Alt, and other split sequences are dropped
instead of being typed as commands. A fixture splits a paste after its
first byte to test this. A paste that also loses its end marker ends at
the end of its burst of keys.

## Live evidence

Unless an entry names another platform, runs used WSL2 on Linux x86_64.
All used an existing subscription sign-in and an empty or scratch
working directory.

### 2026-12-01 · Claude Code 2.1.333 · protocol and first managed session

- **Observed.** `initialize` listed every model with its effort levels. A
  `/model opus` prompt reached `PreModelSwitch` with source `command` and
  was denied; AED's switches arrived with source `sdk`. A switch sent
  while a turn ran Bash calls took effect at the next call of that turn.
  In AED, Sonnet's effort fell from medium to low and the host confirmed
  it 0.2 s later; grace expired at 14 s, the host confirmed Haiku at 15 s,
  and the next response in the same turn reported `claude-haiku-5-5`.
  After the operator recharged, Haiku recalled a marker set before the
  switch. The agent read `aed_status` once and filed one request; neither
  changed the charge.
- **Establishes.** Model and effort follow the deck inside a running turn,
  with context kept.
- **Does not establish.** Effort as executed, or any effect on task
  quality.

### 2026-12-01 · Claude Code 2.1.330 · transition integrity and cache

- **Observed.** One `apply_flag_settings` with model and effort applied
  both and passed through `PreModelSwitch`. A bare model switch kept the
  current effort. An invalid effort was accepted with a success reply and
  changed nothing. Inside one turn, an effort change kept the prompt cache
  (27,577 read, 61 written); a first switch to another model wrote the
  context (27,700) and was reported beforehand as 27,695 context tokens.
  In a later downgrade and quick promotion, Haiku read 23,609 cached and
  wrote none, and the return to Sonnet wrote 480 tokens against an
  estimate for a full re-cache.
- **Establishes.** AED's single request plus confirmation is the right
  sequence; switching cost depends on whether the target model's cache is
  warm, and the host's estimate is an upper bound.

The estimate in the preceding entry covered the potential re-cache for that
switch. The comparison in that run does not establish a general upper
bound on cache writes or switch cost.

### 2026-12-01 · Claude Code 2.1.330 · continuity and awareness

- **Observed.** A session closed and resumed with `aed run claude --resume`
  kept its native ID and its deck (Sonnet / high, 54.8%) and recalled a
  marker from before the restart. With the deck nearly empty, the agent
  received the note "AED: the operator's deck moved from
  claude-sonnet-5-5 to claude-haiku-5-5 / xhigh" after its first tool call
  and quoted it.

### 2026-12-01 · Claude Code 2.1.330 · one real task, three operators

A small Python project with a parsing defect, a missing `--since` option
and a 20-second test, tiers `sonnet,haiku`, default timing. A script
played the operator and approved tools.

| Operator | Time | Actions | Target capability | Outcome |
| --- | --- | --- | --- | --- |
| Pump, recharging below 45% | 122 s | 14 strokes | Sonnet high–max | tests pass, option added |
| None | 285 s | — | Sonnet, then Haiku mid-task (40% of the time at low) | tests pass, option added |
| Stove, a log when the firebox ran low | 158 s | 5 logs | Sonnet max 95% of the time | tests pass, option added |

- **Establishes.** Real work continued across a mid-task downgrade, and the
  two instruments ask for different amounts of operator attention.
- **Does not establish.** Any quality or speed difference: each condition
  ran once, and a script is not a person at the keyboard.

### 2026-12-01 · Claude Code 2.1.330 · notices without an operator

The same task with tiers `sonnet,haiku`, 20% initial charge, a 60-second
cycle and no operator.

- **Observed.** The deck went critical, downgraded to Haiku mid-task and
  then ran Haiku down to its own critical state. The session transcript
  shows both notes in the agent's context: the tier change, and "charge is
  at zero … aed_request_resources can ask the operator". The agent called
  neither `aed_status` nor `aed_request_resources`, finished in 131 s, and
  the tests passed afterwards.
- **Establishes.** Delivered notices do not, by themselves, lead the agent
  to ask for resources on a task it can finish anyway.
- **Does not establish.** How the agent behaves on a task that needs more
  capability than it has, or with other wording.

### Codex CLI 0.172.0 · managed thread

- **Observed.** The catalog listed ten models. The agent called
  `aed_status`, asked for more effort and held a marker. At the end of
  grace the target became `gpt-6-luna / max` while the running turn kept
  `gpt-6.2-sol / low`; the next submission waited for the host's settings
  notification, recalled the marker and read a local file. No reroute
  occurred.
- **Does not establish.** Backend model and effort execution, or cache
  effects.

### 2026-12-01 · Codex CLI 0.172.0 · continuity, usage and approval

- **Observed.** A `gpt-6-luna` thread closed and resumed with
  `aed run codex --resume` kept its thread ID and deck (`max`, 94%), and
  the agent recalled a marker set before the restart. `tokenUsage.last`
  reported `inputTokens` 17,112, `outputTokens` 62,
  `reasoningOutputTokens` 45 and `totalTokens` 17,174, so in this report
  reasoning output was counted within `outputTokens`. A request to run a
  command writing outside the workspace reached AED as an approval with
  the command, directory and Codex's reason; declining it left the file
  uncreated and the turn completed.
- **Does not establish.** How Codex counts cached input, since none was
  cached in this run.


### 2026-12-01 to 2026-12-02 · Installed hosts and native session boundaries

- **Host-reported.** Claude Code 2.1.330 `initialize` provided aliases,
  resolved models and model-specific effort lists. One older model omitted
  effort levels. `get_settings` independently reported the effective model
  and effort. The native auth command and initialization described the
  active provider. AED does not retain the account identity fields.
- **Host-reported.** Codex CLI 0.172.0 returned its configured model through
  `config/read` and advertised a catalog with per-model effort lists
  through `model/list`. `account/read` reported the authentication
  requirement separately. A single `account/rateLimits/read` probe
  returned multiple buckets, including the legacy single-bucket view, and
  an explicit `ordinaryUsageAllowed` field. The generated schema exposes
  `account/updated` and `account/rateLimits/updated`. The CLI rejected
  `--profile` for `app-server`; AED's home selector uses `CODEX_HOME`.
- **Observed.** A short managed turn ran and resumed on Claude Code with
  `claude-haiku-5-5` and on Codex with `gpt-6-luna`. Both hosts confirmed
  `high`. Claude reported the serving model. Codex reported no reroute.
  The effective default also opened on both hosts without starting a turn.
- **Observed.** Claude Code's native fork recalled a marker from a closed,
  unmanaged conversation under a distinct managed session ID.
- **Tested.** Restricted startup catalogs, fixed single-effort tiers,
  sign-in failure, refused resumes with a different native home or
  provider, native read-only/never approval settings, provider-block drain, and SIGTERM
  during a stalled startup use credential-free fixtures. The unattended
  catch-up regression covers years of elapsed deck time. A separate
  completed-turn fixture restored the terminal after SIGSTOP, SIGCONT,
  and SIGTERM. The original CPU incident was not reproduced.
- **Observed.** A Herdr pane displayed the revised Stove. A key press added
  fuel and the damper control visibly changed state. Pseudo-terminal
  captures also show the 40×16 layout.


### 2026-12-02 · Provider readouts and instrument focus

- **Host-reported.** Claude Code 2.1.330 reported its provider and sign-in
  through native auth status and returned a subscription quota window in
  response to `get_usage` with `skip_behaviors`. The installed SDK schema
  describes `rate_limit_event`. Codex CLI 0.172.0 returned separate
  metered buckets and reset fields through `account/rateLimits/read`.
  The AED view displayed the reported windows for both hosts without
  submitting a model turn.
- **Tested.** Protocol fixtures exercised a multi-bucket read with a
  newer notification arriving before its reply, sign-out and sign-in,
  rejection after an authentication-kind change, and Claude's
  subscription event. Account identifiers stayed out of the readout.
- **Tested.** Recorded Pump, Stove and Clockwork at 42×26, 31×14, 40×9
  and 125×26. The narrow Stove renders a separate damper control, and
  the short Clockwork keeps the spring and wind control in view. A
  fixture verified that focus loss cancels a Clockwork drag.


### 2026-12-02 · Host cleanup and nested pane identity

- **Recorded.** A December 1 incident recording used Pump with Sonnet and
  Haiku, 8% initial charge, a 60-second cycle, a two-second grace period
  and idle drain at the working rate. Its matching native transcript
  reports Claude Code 2.1.330. It records completion at 28.038 seconds
  and `session_end` at 28.590 seconds. The recording schema matches the
  code around `17354f4`; the executable revision was not embedded. That
  version wrote `session_end` before terminal restoration and process
  cleanup. The trace contains no protocol-disconnect event or CPU sample.
  The reported high-CPU process was not reproduced.
- **Tested.** The previous AED build stayed open after a fixture host
  exited while a descendant held its stdout. Quitting left that
  descendant alive. A separate host fixture attempting to flush a final
  event burst did not finish. The new build detects the former exit,
  cleans the owned process group, and drains the latter burst. A
  blocked protocol write also shuts down on SIGTERM in the fixture. An
  intentionally detached descriptor holder does not strand AED or receive
  a signal intended for the owned group.
- **Observed.** With Herdr 0.9.5, a normal Claude Code 2.1.331 interactive
  session reported its identity. Replaying a nested resume notification
  through the installed Claude hook replaced that ID in a disposable
  pane using the previous AED build. Fixture children launched by the
  new build could not update the pane through the installed Claude and
  Codex hooks. This is a launch-environment test in the running Herdr
  application. The installed Codex catalog worked outside Herdr. The
  ordinary Codex pane test did not establish a recorded native session
  ID, and the separate Codex daemon scenario was not exercised.
- **Read in the installed client.** Claude Code 2.1.331 gives the
  commands a session runs its session ID, a child-session marker, its
  effort level, its trace context and a socket and token for messaging
  it. The same client lists those variables for removal before it starts
  an independent process. A fixture verified that managed Claude and
  Codex children receive none of them, and still receive proxy, provider
  and native-home settings.

### 2026-12-02 · Flywheel

- **Tested.** The Flywheel's signed drag, focus cancellation, decaying
  output and long-gap depletion were exercised with terminal and
  deterministic fixtures. Recorded a 42×24 dark view and a 31×12
  light-background, monochrome, reduced-motion view.
- **Observed.** Keyboard taps brought the rotor through the generating
  threshold in a Herdr pane. In a scratch development task, Claude
  Code 2.1.331 changed a clamp function and passed its bounds test.
  Seven scripted taps brought the Flywheel to full speed. The host
  reported Haiku for the responses. This run establishes operation
  during real work. It provides no comparison of operator attention
  or task quality between instruments.

### 2026-12-02 · Inherited identity in the installed client, and a second pane

- **Observed.** AED was started from a shell that a Claude Code 2.1.331
  session had opened in a Herdr pane, so the shell carried the pane's
  identifiers and the session's ID and messaging token. `aed models
  claude` started the installed Claude Code for catalog discovery, which
  makes no model call. That child received `HERDR_ENV`, `HERDR_BIN_PATH`,
  `HOME` and `PATH` and none of the pane or session identifiers, and the
  catalog was read normally.
- **Tested.** With the Codex fixture, a controller pane was refused for a
  wrong pairing code, then paired, worked the pump during a native
  approval it could not answer, and detached. The owning AED recorded its
  stroke as remote and removed the socket on exit. Both panes were
  inspected at 90×24 and 40×16. No live model turn was run with a
  controller attached.

### 2026-12-02 · A real task operated from a second pane

- **Observed.** Claude Code 2.1.331 with a Sonnet → Haiku deck, and Codex
  CLI 0.172.0 on its native default model, each fixed a deliberately
  broken `median` in a scratch project while a scripted operator worked
  the instrument only from a paired `aed control` pane: a Flywheel for
  Claude and a Stove for Codex. In both runs the controller paired before
  the first prompt, the session pane switched to the conversation, the
  agent's change passed the project's tests when rerun afterwards, the
  controller detached and paired again, and the event log counted every
  operator action as remote. During Codex's command approval the
  controller showed that an approval was waiting in the session pane,
  and the approval was answered there. Rising charge raised the target
  effort during both turns. Claude Code confirmed its change within
  0.082 s. Codex kept running the turn at its starting effort and showed
  the new target as pending until a next turn, which this run did not
  start. The scripted operator was not a person, and each task was a
  single short run.
- **Fixed.** The control socket first lived beside the session records.
  Under a long `XDG_STATE_HOME` its path exceeded the Unix socket limit
  and the session could not accept a controller. It now lives in
  `$XDG_RUNTIME_DIR/aed`.

### 2026-12-02 · Other hosts, read from source

No adapter exists for these hosts, and no model call was made. The
findings come from each project's source and documentation at its
2026-12-01 or 2026-12-02 head, and from a local OpenCode 2.4.1 binary.

- **Pi 1.7.0** (RPC mode, JSON lines over stdio). It lists models and
  thinking levels, sets both with `set_model` and `set_thinking_level`,
  and reads them before every provider request, so a change applies from
  the next model call. Each assistant message reports the model that
  served it and the thinking level used. Pi has no native approvals, and
  any loaded extension can change the model, so an adapter would need an
  AED extension for approvals and AED's tools and would have to load only
  that extension. This is the most promising candidate for a prototype.
- **OpenCode 2.4.1** (an HTTP server marked experimental). It lists models
  with effort variants, sets a session's model and variant for the next
  model call, reports the model of each step, asks for permissions, and
  can host the client's MCP tools. Plugins and commands can switch the
  model without the client's consent, so AED could only detect such a
  change afterwards.
- **ACP** (Agent Client Protocol). Configuration options include model
  and thought level, but the protocol defines no point at which a change
  applies and does not report the model that served a request, and an
  agent may change its own options and only notify the client. It would
  lose host confirmation and operator authority that the native Claude
  Code and Codex interfaces provide.

### 2026-12-02 · Pi 1.7.0 · managed sessions without a model

`@earendil-works/pi-coding-agent` 1.7.0 from a scratch npm install, run by
AED with `PI_OFFLINE=1`, an empty home directory and a scratch Pi agent
directory selected with `--host-home`. Its only provider was a local
OpenAI-compatible stand-in that answers from a fixed script (call
`aed_status`, then `aed_request_resources`, then `bash`, then reply). No
model or real provider was contacted.

- **Checked.** `aed models pi` listed both stand-in models with the
  levels Pi reported for each (`off` to `xhigh` without `minimal` for the
  reasoning model, `off` for the other). AED loaded only its extension, Pi
  reported it loaded with both tools active and its version as 1.7.0,
  and `get_state` confirmed each target. Both AED tools answered through
  the extension, the `bash` call waited for an approval and ran once
  approved, and the run completed. Usage arrived under Pi's field names,
  per response and for the session. A deck that ran out on the first tier
  moved to the second while idle, Pi confirmed it, and every provider
  request afterwards named the second model. Esc during a pending
  approval aborted the run. A recorded session resumed with its deck.
  In a fourth session the deck ran out while a `bash` approval waited
  inside a run; Pi confirmed the new tier then, and the run's next
  provider request used it. The extension's private directory was gone
  after each session.
- **Not established.** Anything a real provider does: whether it honours
  the thinking level, how it names the model it served, its errors,
  retries and limits. The stand-in returns at once, so a change applied
  between AED's `set_model` and `set_thinking_level` was not exercised.
  A level Pi clamps was seen in Pi's RPC directly (`max` became `xhigh`)
  and under AED only in the fixture, because AED requests only levels Pi
  listed. Native Windows was not tried.

### 2026-12-02 · OpenCode 2.4.1 · managed sessions without a model

The installed OpenCode 2.4.1 Linux x86-64 binary, run by AED in a scratch
directory with an empty home and scratch XDG directories. Its native
configuration defined one local OpenAI-compatible stand-in provider with
two models of three reasoning efforts each, a user plugin that writes a
marker file when it loads, a command naming another model, and a rule
that shell commands ask first. Model catalog fetches and updates were
off. The stand-in answered from a fixed script (call `aed_status`, then
`aed_request_resources`, then two shell commands, then reply) and
recorded each request's model, reasoning effort and tools. No model or
real provider was contacted.

- **Checked.** `aed models opencode` listed both stand-in models with
  their variants, beside the free models in OpenCode's bundled catalog.
  The user plugin did not load. AED's tools reached the agent through
  OpenCode's Code Mode `execute` tool and answered; the subagent and
  question tools were absent from every request. The first shell command
  waited for an approval and ran once approved. While the second waited,
  the deck ran out and moved to the second tier, OpenCode confirmed it,
  and the next provider request went out on that model at `high`.
  Declined, the second command did not run, the agent received AED's
  message and the turn completed. The steps reported the confirmed model
  and variant, and usage arrived under OpenCode's names. A resumed
  session kept its ID and deck, its request used the recorded tier, and
  Esc during a slow request ended the turn as interrupted. With a user
  policy allowing the plugin, the plugin loaded and AED refused to start,
  naming it. The agent's Code Mode catalog listed OpenCode's session
  rename tool but not the move tool AED denies.
- **Checked, closing mid-turn.** OpenCode's background service resumes,
  when it starts, a turn whose in-flight record a shutdown left. As a
  control, AED was killed while a provider request was in flight; the
  service, started next on the same data, sent the stand-in a new request
  beginning "The server restarted while you were working". When AED was
  closed with Ctrl+C at the same point instead, it interrupted the session
  and exited in about half a second, and the service sent no request in
  the 12 seconds it was watched.
- **Found.** Before its plugins are active OpenCode lists a catalog
  without the providers they contribute; an early read missed the
  stand-in, so AED waits for activation as OpenCode's own CLI does. A
  rejected permission without a message ended the turn (`aborted`), so
  AED sends one. A client MCP server is absent from OpenCode's list of MCP
  servers, so OpenCode's request for the tool list is AED's evidence that
  the tools are attached.
- **Not established.** Anything a real provider does: whether it honours
  the variant, how it names the model it served, its errors, retries and
  limits. A model selection from another source, a plugin loaded during a
  session, and a switch the server refuses or applies differently were
  exercised only in fixtures; the check made no selection from another
  client, though another process of the same user could read the server's
  password from its environment and make one. A
  plugin that a user policy allows runs its setup before AED refuses.
  Native Windows and macOS were not tried.

### 2026-12-02 · Pi 1.7.0 · a model request between two settings commands

- **Checked** with the real Pi 1.7.0 binary, offline, against a local
  stand-in that answers slowly and over several model requests, and a
  proxy that delayed `set_thinking_level` by 2.5 seconds. Before this
  change, three model requests during a downgrade went out on the new
  model with no reasoning effort while AED's target was `high`, and AED
  showed no mismatch. With the extension holding each request until AED
  confirms the whole target, the first request after the change waited
  for the confirmation and went out on the new model at `high`, and a
  later change to `medium` held its request the same way. The level Pi
  picks for a model switch was seen to follow the user's Pi settings
  (`defaultThinkingLevel` or a per-model level).
- **Not available.** This machine has no Pi command on its path and no
  Pi credentials, so no run with a real provider or model has been made.


### 2026-12-02 · Codex CLI 0.146.0 · native Windows 11

A Windows GNU build of AED, driven through ConPTY from Windows Python,
with Codex installed by npm and its existing sign-in.

- **Observed.** `aed models codex` started Codex through its `codex.cmd`
  wrapper inside a job object and listed three models with their effort
  levels in about a second, three times in a row. An earlier build's
  catalog request had timed out once; the cause was not found. The
  native `config.toml` named a model this Codex did not list, and AED
  stopped; it now names that configured model. With `--tiers` taken from
  the catalog, Codex started a thread and confirmed `gpt-5.6-sol / max`.
  The first turn ran until Codex reported `usageLimitExceeded`. AED
  showed the account limit, held the drain at zero while blocked,
  accepted Pump strokes and exited normally, leaving its record in
  `%LOCALAPPDATA%\aed\sessions`.
- **Not established.** A completed model turn on Windows, a resume with a
  real model, or a controller on a live Windows session. The account's
  limit ended the turn before a reply.

### 2026-12-02 · Claude Code 2.1.331 · a downgrade within one response

Recorded for `docs/live.gif` on Linux x86_64 under WSL2, with a Sonnet →
Haiku deck, 10% initial charge, a 30-second cycle and a 3-second grace.

- **Observed.** The deck reached zero 2.3 s into the turn, and the target
  moved to `claude-haiku-5-5 / max` when grace ended. Claude Code confirmed
  Haiku 0.17 s later. The response already in progress reported
  `claude-sonnet-5-5`; it had started before the change.
- **Observed.** Claude Code answered `initialize` only after the user's
  `SessionStart` hooks ran, about 6 s on this machine, and once took longer
  than AED's former 15 s limit. AED now waits up to 75 s for it.

### 2026-12-02 · A terminal that goes away

- **Tested.** Closing the pseudo-terminal of a running `aed run` left the
  previous build at about 95% CPU, ignoring SIGINT and SIGTERM, because
  crossterm 0.29 keeps reading a terminal that reports end of file or an
  error ([#1](https://github.com/swarea/agent-effort-deck/issues/1)). This
  matches the reported high-CPU incidents of December 1 and 2. AED now
  waits on the terminal itself and lets crossterm read only while it is
  there: a fixture closes the terminal, with and without a following
  SIGTERM, and AED exits within a second with 129 or 143 and its host
  gone. A deliberately stuck build showed the new backstop ending AED and
  its host 3.1 s after SIGTERM.

### 2026-12-02 · Copilot CLI 1.0.119 · managed sessions without a model

The installed `@github/copilot` 1.0.119 Linux x86-64 binary, in a scratch
directory with an empty home, scratch XDG directories and no sign-in or
token. `COPILOT_OFFLINE=true` kept it off the network; offline mode
requires a provider variable, so `COPILOT_PROVIDER_BASE_URL` and
`COPILOT_MODEL` named a local OpenAI-compatible stand-in that answers
from a fixed script (call `aed_status`, run a shell command, or reply)
and records each request's model, reasoning effort and tools. No model
or real provider was contacted.

- **Checked, the binary alone.** `aed models copilot` started Copilot,
  which answered `connect` with its version and refused `models.list`
  with "Not authenticated"; AED stopped with that reason and a hint to
  sign in.
- **Checked, through a relay.** Copilot's headless server lists models
  only for a signed-in user and takes providers only from its client:
  `providers.resolveContext` refused a client that is not its own
  terminal interface, and a `providers.json` in `COPILOT_HOME` was not
  used. A scratch relay between AED and the real binary therefore
  answered `models.list` with a two-model stand-in catalog and added the
  stand-in provider to `session.create` and `session.resume`, and passed
  every other message through unchanged. Under AED the real binary then
  created the session with AED's ID; listed no delegation tool and both
  AED tools, in the tool list AED read back and in every provider
  request; confirmed a downgrade made while idle, after which every
  request named the second model at `high`; answered `aed_status`; ran an
  approved shell command; passed a declined one to the agent as
  "denied-interactively-by-user" with AED's message, and the turn
  completed; ended a turn on Esc after `session.abort` with `session.idle`
  `aborted`; resumed the recorded session with its
  history, and its request used the recorded tier; applied an effort
  raised by pumping while a shell approval waited to the next request of
  the same turn (`medium`, then `high`); held a downgrade that came due
  during a three-second request until the turn ended, then switched, so
  the next turn's request used the new model; and, without `--tiers`,
  started on the model the session reported. Usage arrived under
  Copilot's names.
- **Protocol only.** Driven directly by a probe, the same binary refused
  `session.model.switchTo` to a model outside `allowedModels`, sent a
  `/model` prompt to the provider as text without switching, reported a
  switch made inside a turn as `applied` with `deferred: true` before it
  applied at the turn's end, and accepted an unknown effort and an
  unregistered model id without an error.
- **Not established.** Anything with a sign-in or a real provider: the
  real catalog and its efforts, whether a provider honours the effort,
  Copilot's provider errors and limits, and the background helpers that
  run under server-side feature flags, which the stand-in session never
  started. Turns Copilot starts by itself were not exercised, and the
  interrupt at close only in a fixture. Native Windows and macOS were not tried.

### 2026-12-03 · Copilot CLI 1.0.119 · tool allowlist and unreported changes

The same binary and offline setup as the entry above, after a review of
the adapter.

- **Protocol only.** `session.tools.getBuiltinDescriptors` listed 31
  built-in tools, among them `manage_schedule`, `context_board`,
  `send_inbox`, `read_inbox`, `ask_user`, `exit_plan_mode` and tool
  search beside the delegation tools. With `tools.availableTools` set at
  session creation, the session's tool list and every provider request
  held only listed tools, and Copilot reported an unknown name in the
  list as a `session.info`, without an error. A `setReasoningEffort` to
  the effort the session already had was answered without a
  `session.model_change`; a `switchTo` to the current model and effort
  reported one. A switch queued behind a running turn and then
  `session.abort` left the session on its old model, with no
  `session.model_change`, and the next turn ran on the old model.
- **Checked.** Under AED through the relay, with the allowlist and the
  GitHub MCP server disabled in `session.create` and `session.resume`,
  every provider request offered only tools from AED's list, and the
  earlier checks gave the same results. Offline, Copilot starts no
  GitHub MCP server either way, so the effect of disabling it was not
  seen.

### 2026-12-03 · macOS and Linux · orderly terminal hang-up

On both macOS runners, samples placed AED in Crossterm 0.29's Mio
reader after SIGHUP had reached AED's signal handler. A Darwin trace
showed the system poll interrupted by the signal just before Crossterm
entered its read loop. Another trace reported `POLLIN | POLLHUP` after a
failed draw. Counting readable bytes with `FIONREAD` did not cover the
closure between the two polls.

The Unix input path now uses Crossterm's poll-based backend. Raw reads
can finish when an input sequence is incomplete, and an interrupted
system poll returns control to AED. Linux, Apple Silicon and Intel
fixtures confirmed terminal hang-up closes the session and interrupts
OpenCode. This is pseudo-terminal evidence. SIGKILL and a process crash
cannot run the orderly shutdown path.

### 2026-12-03 · Codex CLI 0.173.0 · combined view

On Linux under WSL2, an authenticated AED session completed a read-only
parser review with `gpt-6.2-sol` at the host-confirmed `xhigh` setting.
AED displayed streamed text, command activity, and the turn result while
the Clockwork supplied the deck. A separate short turn from a pasted
parser example produced the [combined-view capture](live.png). The host
reported usage under its native token field names.

### 2026-12-03 · OpenCode 2.4.1 · authenticated Anthropic session

In Linux under WSL, AED ran two turns on `anthropic/claude-haiku-4-5`
with an existing Anthropic sign-in. A Pump stroke raised the target
from `none` to `high` between turns. Each session read and step reported
the selected model and variant. After closing and reopening AED,
the same native session retained `high` and the next turn recalled the
earlier reply. In a second session, a workspace permission rule
required approval for a read-only shell command. AED raised the variant
from `none` to `high` while the command waited. The confirming read
reported `high` while the last observed step still showed `none`.
After approving once, OpenCode reported `high` on the following step
of the same turn. Live model switching between different IDs remains
unverified. [OpenCode permissions](https://opencode.ai/docs/permissions)

### 2026-12-03 · Copilot CLI 1.0.119 · authenticated GitHub session

In Linux under WSL, AED listed 17 catalog rows through the signed-in
CLI. Copilot advertised `rg` as its built-in search tool. AED now
accepts that documented alias alongside `grep` and still reads back
the full tool list. Two turns with `gpt-6-luna` completed at `none`
and `low` after a Pump stroke. Copilot confirmed the settings and
reported the corresponding effort on each call. The second turn
recalled the first reply.

A separate session called `aed_status` on `gpt-5.6-luna` at `low`.
The operator promoted the deck to `gpt-6-luna` at `low`, and the next
turn used the new model and recalled the earlier reply. Copilot had
rejected a previous switch to `gpt-5.6-luna` at the advertised `none`
level. AED kept the last confirmed model and surfaced the rejection.
[Copilot command reference](https://docs.github.com/en/copilot/reference/copilot-cli-reference/cli-command-reference)

## Native host investigations

### 2026-12-02 · OpenCode 1.2.27 · native Windows 11

- **Observed.** `aed models opencode` started the npm-installed OpenCode
  through its `opencode.cmd` wrapper. OpenCode 1.2.27 has no
  `serve --stdio`, printed its usage instead of an address, and AED
  stopped; it now says that it needs that server mode and names the
  version it was checked with. No server process remained. No model call
  was made.
- **Not established.** AED with OpenCode 2.4.1 on Windows or macOS.

### 2026-12-02 · More hosts, from source and offline binaries

No adapter followed from these, except as noted, and no model call was
made: each binary ran with an empty home, no credentials and a dead or
stand-in endpoint. Versions are the latest releases on this date.

- **Copilot CLI 1.0.119** (`copilot --headless --stdio`, JSON-RPC). The
  most promising: it lists models with their efforts, sets both in one
  request, reads them back, reports for each call the model and effort it
  used and the provider's model name, takes client tools and answers
  approvals, and a session can drop its delegation tools and allow only
  chosen models. A model switch applies at the next turn yet answers
  `applied` at once, it accepted an effort and a model it does not list,
  and every method is marked experimental in a closed-source client.
- **Kimi Code 2.8.1** (its own HTTP and WebSocket API). Sets model and
  thinking per session from the next turn and can disable delegation, but
  reports no model per response, accepted an unlisted level, and has no
  way to add a client's tools to one session.
- **Qwen Code 0.29.2, Goose 1.61.1, Mistral Vibe 3.2.0.** Each can set a
  model and an effort level, but the agent or its configuration can
  change the model outside the client (skills, prompt prefixes, fallback
  models, subagents or agent profiles), and only Goose reports the model
  each response used.
- **Gemini CLI 0.72.0.** Not governable: setting a nonexistent model
  succeeded, there is no effort control at run time, and its router can
  replace an explicit model.
- **ACP** (schema 1.35). The specification now leaves when a setting
  applies to the agent, reports no model or effort per request, lets the
  agent change its own options, and has no way to switch off subagents.
  A host's ACP mode is therefore no substitute for its native interface.

### 2026-12-02 · OpenCode 2.4.1 · local provider stand-in

- The native HTTP API changed model and named variant at the next
  provider request within one turn. Session reads confirmed the
  selection. A plugin changed outbound effort while the step event
  kept reporting the selected variant. The event describes OpenCode's
  selection. The stand-in's distinct response model was absent from the
  event stream. [OpenCode API](https://opencode.ai/docs/api)
- An ephemeral loopback server rejected anonymous session reads,
  interrupted a delayed request and exited when its stdio lease closed.
  An earlier user policy overrode an inline plugin deny. A dedicated
  configuration directory excluded the plugin while retaining the
  synthetic provider. The recovered run also exercised one-time
  permission replies and an experimental client MCP tool.
  [Standalone launcher](https://github.com/anomalyco/opencode/blob/v2.4.1/packages/cli/src/services/standalone.ts)
  [Configuration precedence](https://github.com/anomalyco/opencode/blob/v2.4.1/packages/core/src/config.ts)
- Native ACP set and confirmed the model and effort together, rejected
  an invalid effort, and retained them through load and fork. The stand-in
  observed a high-effort conversation request and a separate low-effort
  title request. The ACP stream contained text and usage without either
  call's model and effort. [OpenCode ACP](https://opencode.ai/docs/cli/acp/)

This investigation left open how a managed launch could preserve native
authentication while constraining plugins, auxiliary calls and
delegation. All model requests in these experiments went to a
fixed-response local provider. The experimental adapter that followed
and its own evidence are recorded in the OpenCode table and in
"OpenCode 2.4.1 · managed sessions without a model" above.

### 2026-12-03 · Cursor Agent and Auggie

Both Linux binaries answered ACP `initialize` over stdio without
credentials. Cursor Agent `2026.12.02-8b70b6c` required login before
`session/new`. Its CLI offers parameterized model selection,
resumable chats and a JSON event stream in print mode. The local
harness in `@cursor/sdk` 1.5.3 exposes a parameterized model catalog,
a per-send selection, run model fields and tool allowlists. These
declarations make it a candidate for next-turn control.
[Cursor CLI](https://cursor.com/docs/cli/overview) · [Cursor SDK](https://www.npmjs.com/package/@cursor/sdk/v/1.5.3)

Auggie `1.2.3` opened an offline ACP session with an empty model
selector and advertised session load and resume. Its native CLI has
per-model thinking selection and permission rules. The package is
based on Pi and also offers a separate RPC mode. The offline CLI
returned no selectable models.
[Auggie CLI reference](https://docs.augmentcode.com/cli/reference) · [Auggie harness](https://www.augmentcode.com/blog/auggie-cli-harness-rebuild-53-percent-cheaper)

Runtime read-back, application boundaries, and delegation controls
remain unverified for both hosts. AED has no adapter for either.
