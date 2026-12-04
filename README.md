<div align="center">

<img src="docs/assets/mark.png" alt="" width="96" height="96">

# Agent Effort Deck

**An interactive terminal instrument for governing AI agent models and reasoning effort.**

[Try the demo](#try-it) · [Run an agent](#run-an-agent) · [Configuration](docs/how-it-works.md#configure-aed) · [Compatibility](docs/compatibility.md)

</div>

Work a pump, feed a stove, or time a push to a pendulum while your coding agent works. AED turns your input into charge. As charge runs down, the deck lowers reasoning effort, then moves to the next model in the order you set. It makes those changes through the agent’s native interface and shows what the host confirms.

<p align="center"><img src="docs/pump.gif" width="400" alt="Upright Pump recovering from critical charge, dropping from Opus to Sonnet, then pumping back up to Opus."></p>

## Try it

AED is unreleased. Build from a checkout with Git and Rust 1.88 or later. On Windows, use a Rust toolchain with the MSVC build tools and run AED in a native terminal.

```sh
git clone https://github.com/swarea/agent-effort-deck
cd agent-effort-deck
cargo install --locked --path .
aed
```

Cargo installs into its `bin` directory. If your terminal cannot find `aed`, add `~/.cargo/bin` on Unix or `%USERPROFILE%\.cargo\bin` on Windows to your path.

The demo needs no credentials. Press **Space** to operate the mechanism, **F5** to switch instruments, and **Q** to quit. AED prints how long the deck spent at each capability and how many actions you made.

Try a reserve with `aed demo --instrument accumulator --initial 45 --cycle 60 --grace 8`. With the valve shut, press **Space** a few times. The tank fills as the deck drains. When **CRITICAL** appears, press **D** for a burst. Press it again for a steadier flow, and once more to hold what's left.

Select an instrument to see it in motion.

<table>
<tr>
<td valign="top">
<a href="docs/pump.gif"><strong>Pump</strong><br><img src="docs/assets/instruments/pump.png" width="165" alt="Pump rod, cylinder and chamber"></a><br>
Charge the deck with each stroke. Let the chamber refill.
</td>
<td valign="top">
<a href="docs/stove.gif"><strong>Stove</strong><br><img src="docs/assets/instruments/stove.png" width="149" alt="Stove firebox with burning fuel"></a><br>
Add logs in advance. <strong>D</strong> opens the damper for a hotter, shorter burn.
</td>
</tr>
<tr>
<td valign="top">
<a href="docs/clockwork.gif"><strong>Clockwork</strong><br><img src="docs/assets/instruments/clockwork.png" width="113" alt="Clockwork mainspring and rocking balance"></a><br>
Hold <strong>Space</strong> or drag the key to wind. The spring releases steadily.
</td>
<td valign="top">
<a href="docs/flywheel.gif"><strong>Flywheel</strong><br><img src="docs/assets/instruments/flywheel.png" width="84" alt="Flywheel rim, spokes and axle"></a><br>
Tap or swipe right to spin up. Swipe left to brake.
</td>
</tr>
<tr>
<td valign="top">
<a href="docs/accumulator.gif"><strong>Accumulator</strong><br><img src="docs/assets/instruments/accumulator.png" width="155" alt="Accumulator reservoir and valve"></a><br>
Pump into the reservoir. <strong>D</strong> cycles through open, metered, and shut.
</td>
<td valign="top">
<a href="docs/pendulum.gif"><strong>Pendulum</strong><br><img src="docs/assets/instruments/pendulum.png" width="73" alt="Pendulum arm and bob mid-swing"></a><br>
Push with the swing as it crosses the center. The timing cue previews the gain.
</td>
</tr>
</table>

**F5** asks before switching away from an instrument that holds a supply. The adaptive layout gives tall panes an upright gauge and makes room for the mechanism and its controls beside the meter in shallow, wide panes.

![Pump in a shallow pane with a horizontal charge meter and a scale marked with effort levels.](docs/horizontal.png)

Press **F7** to cycle looks, or run `aed looks` and preview one with `aed demo --look workshop`. [Appearance and layout examples](docs/how-it-works.md#appearance)

## Run an agent

Install and sign in to the native CLI first. AED uses that CLI and its existing environment. Start with its active model or supply a deck ordered from the first model you want to run to the last.

```sh
aed run claude
aed run claude --tiers sonnet,haiku --instrument stove
aed models codex
aed choose codex
```

| Host name for `aed run`, `aed models`, and `aed choose` | When the host applies a change |
| --- | --- |
| `claude` · Claude Code | Next model call |
| `codex` · Codex | Next turn |
| `pi` · Pi (experimental) | Next model request |
| `opencode` · OpenCode (experimental) | Next model request |
| `copilot` · GitHub Copilot CLI (experimental) | Model on the next turn, reasoning effort on the next model call |

Claude Code, Codex, OpenCode, and Copilot CLI have been used with real models under AED. Pi has run with its real binary and a local stand-in provider. [Compatibility details](docs/compatibility.md)

Use advertised IDs from `aed models HOST`. Pi and OpenCode use `provider/id`. Add explicit levels with `MODEL=LEVEL/LEVEL`, lowest first, to choose the subset and order to govern. For example, `--tiers opus=high/max,sonnet` uses only high and max on Opus. Copilot CLI requires sign-in even for its model catalog.

`aed choose HOST` accepts the same effort syntax with catalog numbers, such as `2=low/high 1`. Add `--save NAME` to reuse the policy, with optional `--instrument`, `--cycle`, `--grace`, and `--idle-drain`.

### Work in the session

- **Enter** opens or sends a prompt. **Alt+Enter** inserts a line break, **Alt+↑** and **Alt+↓** recall earlier prompts in this session, and **Esc** leaves the draft or interrupts a running turn.
- **Tab** opens the conversation. **Page Up**, **Page Down**, or the mouse wheel let you read earlier output while the agent continues. **End** returns to the latest output. **F3** opens host and provider details.
- **F2** works the instrument while you type. **Y** and **N** answer the visible approval. **Ctrl+C** closes AED and its managed host session.
- **F4** toggles instrument focus. To operate from another pane, run `aed control` there and enter the code the session pane shows. The paired pane works the local instrument, and the session pane follows the conversation. [Controller details](docs/how-it-works.md#operating-from-another-pane)

List your sessions with `aed sessions` and reopen one with `aed run HOST --resume`. Use the same directory and native home. Pass `--host-home DIRECTORY` to select an existing native configuration directory. [Session continuity](docs/how-it-works.md#continuity)

![A Clockwork beside a Codex fixture conversation about a parser boundary case.](docs/combined.png)

The combined view uses a credential-free Codex fixture. [Authenticated Codex session](docs/live.png) · [Watch Claude Code move from Sonnet to Haiku](docs/live.gif)

<details>
<summary>See the two-pane controller</summary>

![A Codex fixture transcript and approved command on the left, with a paired Accumulator holding charge on the right.](docs/controller.png)

The paired panes use a credential-free Codex fixture.

</details>

## Set the pace

A full range drains in 90 seconds while the agent works, and a quarter as fast while it waits for you. At zero charge, a ten-second grace period gives you time to recover before the deck steps down. On the last tier, you must recharge to start another turn. Supply beyond full can promote the deck back up.

Try `--cycle 600 --grace 20 --idle-drain 10` for longer sessions. A report such as a provider rate limit pauses drain. An agent can use AED’s tools to read the current state or request more resources, and the request appears in both panes. Your instrument supplies the charge. [Deck policy, appearance, and key bindings](docs/how-it-works.md#configure-aed)

Charge measures the state of the deck. Host token counts and provider rate limits keep their native units. AED’s boundary is the managed session and the permissions of its native agent. The agent can still run processes through its shell. [Governance and its limits](docs/how-it-works.md#the-boundary)

## Development

Run `scripts/check.sh` for formatting, lint, unit tests, and terminal fixtures. The GitHub Actions matrix uses Rust 1.88 on Linux, both macOS architectures, and Windows. Use `scripts/package.sh --snapshot` on Linux or macOS, or `python scripts/package.py --snapshot` on Windows, to build and verify a local archive. [Contributor guide](https://github.com/swarea/agent-effort-deck/blob/main/CONTRIBUTING.md)

Remove the locally installed CLI with `cargo uninstall agent-effort-deck`.

[MIT license](LICENSE) · [Changelog](CHANGELOG.md)
