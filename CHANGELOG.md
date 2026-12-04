# Changelog

## Unreleased

The first version, not yet released.

- Give each mechanism a distinct outline and make room for larger
  drawings in tall and wide panes. Keep the Accumulator's flow rate
  visible in narrow panes.
- The Accumulator valve adds a metered position for sustained flow, alongside
  full discharge and holding a reserve.
- Build presets with selected effort levels and pace in `aed choose`. Resume
  retains the saved effort order as long as the native catalog offers those levels.
- Resource requests show when the deck has risen and when the native host
  confirms the higher settings.
- Accept Copilot CLI's `rg` search alias in its managed tool list.

- Tall panes show a scaled upright charge vessel. Shallow panes use a
  filled horizontal meter with effort marks and can move the controls
  alongside the mechanism. Wide panes use larger working parts.
- F7 previews respect explicit presentation flags. Conversation prose
  wraps at words while code retains indentation.
- Use the recording manifest to reproduce demo, look, conversation,
  and paired-controller captures as PNGs or GIFs.

- Wide, shallow panes fit a working mechanism alongside the charge gauge.
  Pendulum shows whether the last push added energy or braked the swing.
  Reduced motion steadies the drawing while keeping the timing cue live.
- Conversation scrolling follows the text you are reading as a reply
  streams. Scroll with Page Up, Page Down, or the mouse wheel.
- Terminal hang-up leaves the input loop on both macOS architectures.
  Copilot waits for the active turn to settle before shutdown on a signal.
  A final event-log line that misses its deadline reports an incomplete log.
- Govern a GitHub Copilot CLI session with `aed run copilot`,
  `aed models copilot` and `aed choose copilot` (experimental). AED starts
  Copilot's headless server with the user's sign-in, offers the agent
  only the built-in tools AED accepts, without delegation, built-in
  subagents or the GitHub MCP server, and reads the tool list back,
  holds the session to the deck's model with an allowlist, switches
  models between turns and changes effort from the next model call, and
  confirms a switch only by Copilot's change event and a read of the
  session. Copilot's background model calls are counted outside the
  deck. Tested against fixtures and the real Copilot CLI 1.0.119 with a
  local stand-in, without a sign-in or a real model.
- Name the levels a tier governs with `--tiers MODEL=LEVEL/LEVEL`, lowest
  first, on every host, for a subset of a model's levels or for variants
  that do not run from least to most effort.
- The pendulum, a sixth instrument: every push goes the same way, so it
  adds to the swing, does little or brakes it depending on when it
  lands. The readout and the control's arrow show what a push would do
  now.
- A session whose terminal goes away ends with status 129 and stops its
  host, instead of reading the closed terminal at full CPU. A signal the
  session cannot act on ends AED and its hosts within three seconds.
- Set a slower deck for long sessions with `[deck]` in the configuration
  file, or per preset: `cycle`, `grace` and `idle_drain` apply to new
  managed sessions, and a flag given for the run still takes precedence.
- Govern an OpenCode session with `aed run opencode`, `aed models opencode`
  and `aed choose opencode` (experimental). AED starts OpenCode's own
  server privately on loopback, refuses to govern while any plugin other
  than OpenCode's built-in ones is loaded, denies subagents and moves in
  the session's own rules, hosts its tools over OpenCode's client MCP
  connection and confirms each model and variant by reading the session.
  Turns OpenCode starts by itself are governed like the operator's, and a
  running turn is interrupted before AED closes, so OpenCode does not
  resume it later outside the deck.
  Tested against fixtures and the real OpenCode 2.4.1 server with a local
  stand-in, not with a real model.
- When a demo closes, it prints how long the deck held each model and
  effort, the time spent critical and the operator's action count, so a
  person can compare instruments by trying each with the same settings.
- On Windows, use the native configuration and state directories,
  launch executable and npm host installs, and pair a controller over a
  local named pipe. A job object owns each managed host process tree.
- Build local snapshots on Linux and macOS as tarballs and on Windows
  as ZIPs.
- Govern a Pi session with `aed run pi`, `aed models pi` and `aed choose pi`
  (experimental). AED loads only its own Pi extension, which carries AED's
  tools and asks for tool approvals, and confirms each model and thinking
  level through Pi's own state. Tested against fixtures and the real Pi
  1.7.0 RPC with a local stand-in, not with a real model.
- Operate a session's instrument from another pane with `aed control`,
  after entering the code the session pane shows. Pair before the first
  prompt; the session pane then follows the conversation, and the
  controller waits for a closed session to reopen.
- The accumulator, a fifth instrument: strokes charge a tank, and its
  charge reaches the deck only through a valve you open, so you
  choose when the agent gets more.
- The pump's chamber refills in 0.4 seconds after a stroke, and a
  quicker stroke delivers only what has refilled. Its handle stays down
  while the key or mouse button is held, where the terminal reports
  releases.
- The conversation keeps earlier turns, shows the commands, edits and
  tools the agent starts, sets off fenced code, says when newer output is
  below, and gives a long draft up to a third of the pane.
- Press F7 to try each look in a pane, and list actions and their keys
  with `aed keys`. The session record and event log are written in the
  background, so a slow disk no longer freezes the instrument.
- `aed sessions` lists open instances that have not started a turn, event
  logs and trace summaries count each kind of operator action per pane,
  and a controller click aimed at controls that have since moved is
  ignored.
- A stove log catches in one second on a burning fire and three in a cold
  firebox, so keeping the fire going pays.
- Choose a named look for a session or controller pane with `--look`:
  built-in `workshop`, `compact` and `quiet`, or your own `[looks.NAME]`.
- Bind keys to actions in `[controls.keys]`, including a direct choice of
  each instrument. Hints follow the bindings, and a controller sends
  actions from its own bindings.
- Switch instruments within a session with F5; the deck is unchanged and
  stored supply stays with the old mechanism. Presets can name the
  instrument a new session starts with.
- Draw each instrument's working parts from its state where there is room:
  the pump's piston and pace, the stove's logs and flames, the clockwork's
  mainspring and balance, and the turning flywheel.
- Build momentum with a Flywheel and preview segmented gauges with F6.
- Construct an ordered policy with the optional native catalog selector.
- Isolate inherited pane identities and drain native output during shutdown.

- Save named host-specific tier policies and presentation preferences.
- Inspect native provider and rate-limit details on demand. Retain account
  sign-out across buffered turn output.
- Focus the instrument, recall recent prompts and select observers by
  qualified session ID.

- Start on the native configured model and select alternate native homes
  per invocation. Fork a closed Claude Code conversation into a new deck.
- Inherit Codex's native execution and approval settings. Pause drain when
  the host reports a provider block.
- Advance empty instruments directly across long scheduling gaps. Save the
  deck on disconnect and cancel stalled startup promptly on a signal.
- Open on the instrument, edit multiline prompts, and choose a horizontal
  gauge or monochrome palette.

- Four instruments. The **pump** supplies charge with each stroke. The
  **stove** burns logs down over time from a three-log firebox, with a
  damper that trades burn time for heat. The **clockwork** winds while its
  key is held or its control is dragged, and releases its spring at a
  steady rate. The **flywheel** builds speed and coasts while its
  generator's output falls.
- Each model tier has its own full range and its own effort levels. At
  zero charge a grace period gives the operator time to recover before the
  deck enters the next tier. Charge supplied beyond full promotes back up.
- While the agent waits on the operator, the deck drains at a quarter of
  the working rate (`--idle-drain`).
- `aed run claude` governs a Claude Code session from the agent's next
  model call, including inside a running turn. `aed run codex` governs a
  Codex thread from its next turn.
- Sessions continue with their exact deck and the instrument's stored
  fuel or spring: `aed run claude --resume`, `aed run codex --resume`,
  `aed sessions`. `--tiers` replaces the policy explicitly without
  refilling the deck. `aed watch` follows a
  session read-only from another pane, or as JSON lines.
- The agent can read the deck and ask the operator for resources. A
  request never adds charge. Claude Code tells the agent when its tier
  changes or a critical period begins.
- AED refuses model switches it did not issue, keeps capability commands
  out of the prompt, and removes the agent's delegation tools.
- `aed demo` runs without credentials. `--events PATH` writes a local log
  of deck and host transitions without prompts or replies.
