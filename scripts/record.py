#!/usr/bin/env python3
"""Render AED pseudo-terminal captures with Pillow and pyte (Python 3.11+, Unix)."""

import argparse
import contextlib
import errno
import fcntl
import json
from itertools import groupby
import os
from pathlib import Path
import pty
import re
import select
import signal
import struct
import sys
import tempfile
import termios
import time
import tomllib

import pyte
from PIL import Image, ImageColor, ImageDraw, ImageFont

ROOT = Path(__file__).resolve().parents[1]
BLOCKS = "▁▂▃▄▅▆▇█"
LEFT_BLOCKS = "▏▎▍▌▋▊▉"
QUADRANTS = " ▘▝▀▖▌▞▛▗▚▐▜▄▙▟█"
ANSI = ("#12181c", "#bb635d", "#73af8f", "#c7a05b",
        "#719ac9", "#a887bd", "#72bbc3", "#d9e3e6",
        "#637984", "#ef8a80", "#a4d0af", "#e5c08a",
        "#9bb9e0", "#cca7e5", "#9ed8db", "#f5faff")
COLORS = dict(zip(("black", "red", "green", "brown", "blue", "magenta", "cyan", "white",
                   "brightblack", "brightred", "brightgreen", "brightbrown",
                   "brightblue", "brightmagenta", "brightcyan", "brightwhite"), ANSI))
COLORS["yellow"] = COLORS["brown"]
COLORS["brightyellow"] = COLORS["brightbrown"]


def dimensions(text):
    columns, rows = (int(n) for n in text.lower().split("x"))
    if not 10 <= columns <= 240 or not 4 <= rows <= 100:
        raise ValueError(f"unsupported terminal size {text}")
    return columns, rows


class Renderer:
    def __init__(self, profile):
        self.font = ImageFont.truetype(profile["font"], profile["font_size"])
        try:
            self.bold = ImageFont.truetype(profile["bold_font"], profile["font_size"])
        except OSError:
            self.bold = self.font
        self.cell_w, self.cell_h = profile.get("cell") or (
            round(self.font.getlength("M")), sum(self.font.getmetrics()) + 1)
        self.margin = profile["margin"]
        self.background = ImageColor.getrgb(profile["background"])
        self.foreground = ImageColor.getrgb(profile["foreground"])

    def color(self, name, fallback):
        if name == "default":
            return fallback
        return ImageColor.getrgb(COLORS.get(name, f"#{name}"))

    def draw(self, screen):
        w, h, m = self.cell_w, self.cell_h, self.margin
        image = Image.new("RGB", (screen.columns * w + 2 * m, screen.lines * h + 2 * m),
                          self.background)
        draw = ImageDraw.Draw(image)
        for y, row in screen.buffer.items():
            for x, cell in row.items():
                left, top = m + x * w, m + y * h
                fg, bg = self.color(cell.fg, self.foreground), self.color(cell.bg, self.background)
                if cell.reverse:
                    fg, bg = bg, fg
                if bg != self.background:
                    draw.rectangle((left, top, left + w - 1, top + h - 1), fill=bg)
                ch = cell.data
                if not ch or not ch.strip():
                    continue
                if ch in QUADRANTS:
                    mask = QUADRANTS.index(ch)
                    x_edges = (left, left + w // 2, left + w)
                    y_edges = (top, top + h // 2, top + h)
                    for bit in range(4):
                        if mask & (1 << bit):
                            dx, dy = bit % 2, bit // 2
                            draw.rectangle((x_edges[dx], y_edges[dy],
                                            x_edges[dx + 1] - 1, y_edges[dy + 1] - 1), fill=fg)
                elif ch in BLOCKS:
                    rows = round((BLOCKS.index(ch) + 1) * h / 8)
                    draw.rectangle((left, top + h - rows, left + w - 1, top + h - 1), fill=fg)
                elif ch in LEFT_BLOCKS:
                    cols = round((LEFT_BLOCKS.index(ch) + 1) * w / 8)
                    draw.rectangle((left, top, left + cols - 1, top + h - 1), fill=fg)
                elif ch == "░":
                    for dx in (0.25, 0.75):
                        for dy in (0.17, 0.5, 0.83):
                            draw.point((left + w * dx, top + h * dy), fill=fg)
                elif len(ch) == 1 and "\u2800" <= ch <= "\u28ff":
                    bits = ord(ch) - 0x2800
                    for bit, (dx, dy) in enumerate(((0, 0), (0, 1), (0, 2), (1, 0),
                                                   (1, 1), (1, 2), (0, 3), (1, 3))):
                        if bits & (1 << bit):
                            cx = left + (dx + 0.5) * w / 2
                            cy = top + (dy + 0.5) * h / 4
                            r = max(0.7, min(w / 2, h / 4) * 0.22)
                            draw.ellipse((cx - r, cy - r, cx + r, cy + r), fill=fg)
                else:
                    font = self.bold if cell.bold else self.font
                    draw.text((left, top + h - font.getmetrics()[1]), ch, font=font,
                              fill=fg, anchor="ls")
        return image

    def panes(self, panes):
        images = [self.draw(pane.screen) for pane in panes]
        if len(images) == 1:
            return images[0]
        gap = self.cell_w
        canvas = Image.new("RGB", (sum(im.width for im in images) + gap * (len(images) - 1),
                                   max(im.height for im in images)), self.background)
        x = 0
        for image in images:
            canvas.paste(image, (x, 0))
            x += image.width + gap
        return canvas


class Pane:
    def __init__(self, command, size, cwd, env):
        self.screen = pyte.Screen(*size)
        self.stream = pyte.ByteStream(self.screen)
        self.query = b""
        self.pid, self.fd = pty.fork()
        if not self.pid:
            try:
                self.winsize(0, size)
                os.chdir(cwd)
                os.execvpe(str(command[0]), command, env)
            except OSError as error:
                print(error, file=sys.stderr, flush=True)
                os._exit(127)

    @staticmethod
    def winsize(fd, size):
        columns, rows = size
        fcntl.ioctl(fd, termios.TIOCSWINSZ, struct.pack("HHHH", rows, columns, 0, 0))

    def resize(self, size):
        self.screen.resize(lines=size[1], columns=size[0])
        self.winsize(self.fd, size)

    def send(self, data):
        while data:
            data = data[os.write(self.fd, data):]

    def read(self):
        try:
            data = os.read(self.fd, 65536)
        except OSError as error:
            if error.errno != errno.EIO:
                raise
            data = b""
        if not data:
            raise EOFError(f"AED closed during capture\n{self.screen_text()}")
        self.stream.feed(data)
        query = self.query + data
        self.query = query[-2:]
        for _ in range(query.count(b"\x1b[c")):
            # Device attributes and kitty keyboard support.
            self.send(b"\x1b[?3u\x1b[?62c")

    def screen_text(self):
        return "\n".join(line.rstrip() for line in self.screen.display)

    def close(self):
        try:
            with contextlib.suppress(ProcessLookupError):
                os.killpg(self.pid, signal.SIGTERM)
            deadline = time.monotonic() + 8
            while time.monotonic() < deadline:
                if os.waitpid(self.pid, os.WNOHANG)[0]:
                    return
                if select.select([self.fd], [], [], 0.03)[0]:
                    with contextlib.suppress(OSError):
                        if not os.read(self.fd, 65536):
                            time.sleep(0.03)
            with contextlib.suppress(ProcessLookupError):
                os.killpg(self.pid, signal.SIGKILL)
            os.waitpid(self.pid, 0)
        finally:
            os.close(self.fd)


KEYS = {
    "space": b" ", "enter": b"\r", "tab": b"\t", "esc": b"\x1b",
    "up": b"\x1b[A", "down": b"\x1b[B", "page-up": b"\x1b[5~",
    "f2": b"\x1bOQ", "f4": b"\x1bOS", "f5": b"\x1b[15~", "f6": b"\x1b[17~",
    "f7": b"\x1b[18~", "space-down": b"\x1b[32;1:1u", "space-repeat": b"\x1b[32;1:2u",
    "space-up": b"\x1b[32;1:3u",
}


class Recording:
    def __init__(self, renderer, interval, animated):
        self.renderer = renderer
        self.interval = interval
        self.animated = animated
        self.frames = []
        self.panes = {}
        self.active = "main"
        self.next_frame = time.monotonic()

    @property
    def pane(self):
        return self.panes[self.active]

    def image(self):
        return self.renderer.panes(self.panes.values())

    def run(self, seconds, pattern=None):
        deadline = time.monotonic() + seconds
        while True:
            now = time.monotonic()
            if self.animated and now >= self.next_frame:
                if any(pane.screen_text().strip() for pane in self.panes.values()):
                    self.frames.append(self.image())
                self.next_frame = now + self.interval
            if pattern and (found := pattern.search(self.pane.screen_text())):
                return found
            if now >= deadline:
                if pattern:
                    raise TimeoutError(f"waiting for {pattern.pattern!r} in {self.active}\n"
                                       f"{self.pane.screen_text()}")
                return None
            ready, _, _ = select.select([pane.fd for pane in self.panes.values()], [], [],
                                        min(0.025, deadline - now))
            for pane in self.panes.values():
                if pane.fd in ready:
                    pane.read()

    def press(self, key):
        """A key pressed and let go. The capture terminal grants kitty key event
        types, so it reports the release of a character key as that protocol does."""
        self.pane.send(KEYS.get(key, key.encode()))
        self.run(0.08)
        character = " " if key == "space" else key
        if len(character) == 1:
            self.pane.send(f"\x1b[{ord(character)};1:3u".encode())

    def step(self, step, command, cwd, env):
        action, *args = step
        if action == "wait":
            self.run(args[0])
        elif action == "see":
            self.run(args[1] if len(args) > 1 else 10, re.compile(args[0]))
        elif action == "key":
            for key in args:
                self.press(key)
        elif action == "tap":
            key, count, gap = args
            for _ in range(count):
                self.press(key)
                self.run(max(0, gap - 0.08))
        elif action == "hold":
            seconds = args[0]
            self.pane.send(KEYS["space-down"])
            end = time.monotonic() + seconds
            while time.monotonic() < end:
                self.run(0.075)
                self.pane.send(KEYS["space-repeat"])
            self.pane.send(KEYS["space-up"])
        elif action == "mouse":
            button, x, y, pressed = args
            self.pane.send(f"\x1b[<{button};{x};{y}{'M' if pressed else 'm'}".encode())
            self.run(0.08)
        elif action == "resize":
            self.pane.resize(dimensions(args[0]))
            self.run(0.2)
        elif action == "pane":
            name, size, *arguments = args
            if name in self.panes:
                raise ValueError(f"duplicate pane {name}")
            self.panes[name] = Pane([command[0], *arguments], dimensions(size), cwd, env)
            self.active = name
        elif action == "focus":
            self.active = args[0]
        elif action == "pair":
            target = self.active
            self.active = args[0]
            code = self.run(10, re.compile(r"Pairing code (\d{6})")).group(1)
            self.active = target
            self.pane.send(code.encode())
        elif action == "prompt":
            self.pane.send(KEYS["enter"])
            self.run(10, re.compile("Enter Send"))
            prompt = args[0].rstrip()
            if not prompt:
                raise ValueError("empty prompt")
            self.pane.send(b"\x1b[200~" + prompt.encode() + b"\x1b[201~")
            # A long draft scrolls to the caret, so the start may be off screen.
            self.run(10, re.compile(re.escape(prompt[-1]) + r"(?: *\n *› )?▏"))
            self.pane.send(KEYS["enter"])
        else:
            raise ValueError(f"unknown recording action {action!r}")

    def save(self, output, crop=None):
        if not any(pane.screen_text().strip() for pane in self.panes.values()):
            raise ValueError("empty capture")
        if crop is not None and (self.animated or len(self.panes) != 1):
            raise ValueError("cell crops need a single-pane PNG")
        output.parent.mkdir(parents=True, exist_ok=True)
        with tempfile.TemporaryDirectory(dir=output.parent, prefix=".aed-record-") as directory:
            temporary = Path(directory) / output.name
            if self.animated:
                frames = [*self.frames, self.image()]
                size = (max(im.width for im in frames), max(im.height for im in frames))
                for at, image in enumerate(frames):
                    if image.size != size:
                        canvas = Image.new("RGB", size, self.renderer.background)
                        canvas.paste(image, (0, 0))
                        frames[at] = canvas
                kept, durations = [], []
                for _, group in groupby(frames, Image.Image.tobytes):
                    images = list(group)
                    kept.append(images[0])
                    durations.append(len(images) * round(self.interval * 1000))
                durations[-1] = max(1100, durations[-1])
                kept[0].save(temporary, save_all=True, append_images=kept[1:],
                             duration=durations, loop=0, optimize=True)
            else:
                image = self.image()
                if crop is not None:
                    x, y, columns, rows = crop
                    if (x < 0 or y < 0 or columns <= 0 or rows <= 0
                            or x + columns > self.pane.screen.columns
                            or y + rows > self.pane.screen.lines):
                        raise ValueError(f"crop {crop} falls outside the terminal")
                    w, h, m = self.renderer.cell_w, self.renderer.cell_h, self.renderer.margin
                    pixels = image.crop((m + x * w, m + y * h,
                                         m + (x + columns) * w, m + (y + rows) * h))
                    image = Image.new("RGB", (columns * w + 2 * m, rows * h + 2 * m),
                                      self.renderer.background)
                    image.paste(pixels, (m, m))
                image.save(temporary, optimize=True)
            os.replace(temporary, output)
        print(output, flush=True)


def capture(output, command, steps, profile, scratch=None, fixture=False, config=None, crop=None):
    env = dict(os.environ, TERM="xterm-256color", COLORTERM="truecolor")
    env.pop("NO_COLOR", None)
    if scratch:
        for kind in ("CONFIG", "STATE", "RUNTIME"):
            directory = scratch / kind.lower()
            directory.mkdir(mode=0o700)
            env[f"XDG_{kind}_HOME" if kind != "RUNTIME" else "XDG_RUNTIME_DIR"] = str(directory)
        if config:
            config_path = scratch / "config/aed"
            config_path.mkdir()
            (config_path / "config.toml").write_text(config, encoding="utf-8")
        if fixture:
            bin_dir = scratch / "bin"
            bin_dir.mkdir()
            (bin_dir / "codex").symlink_to(ROOT / "tests/session.py")
            env.update(PATH=str(bin_dir) + os.pathsep + env.get("PATH", ""),
                       AED_TEST_CODEX_DOCS="1")
    recording = Recording(Renderer(profile), 1 / profile["fps"], output.suffix == ".gif")
    with contextlib.ExitStack() as stack:
        panes = recording.panes
        panes["main"] = Pane(command, dimensions(profile["size"]), scratch or Path.cwd(), env)
        stack.callback(panes["main"].close)
        recording.run(10, re.compile(r"\S"))
        for step in steps:
            recording.step(step, command, scratch or Path.cwd(), env)
            if step[0] == "pane":
                stack.callback(recording.pane.close)
        recording.run(recording.interval)
        recording.save(output, crop)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("assets", nargs="*", help="asset names or groups from recordings.toml")
    parser.add_argument("--all", action="store_true", help="regenerate the credential-free set")
    parser.add_argument("--list", action="store_true")
    parser.add_argument("--aed", type=Path, default=ROOT / "target/release/aed")
    parser.add_argument("--output-dir", type=Path, default=ROOT / "docs")
    parser.add_argument("--profile", help="use another capture profile")
    for setting in ("size", "font", "bold-font", "foreground", "background"):
        parser.add_argument(f"--{setting}")
    parser.add_argument("--font-size", type=int)
    parser.add_argument("--fps", type=int)
    parser.add_argument("--cell", type=lambda text: tuple(map(int, text.split("x"))), metavar="WIDTHxHEIGHT")
    parser.add_argument("--manifest", type=Path, default=ROOT / "scripts/recordings.toml")
    parser.add_argument("--output", type=Path, help="PNG or GIF for an ad hoc capture")
    parser.add_argument("--step", action="append", default=[], help="ad hoc step as a JSON array")
    parser.add_argument("--command", nargs=argparse.REMAINDER, help="ad hoc command and arguments")
    args = parser.parse_args()
    config = tomllib.loads(args.manifest.read_text(encoding="utf-8"))
    scenarios = config["scenarios"]
    if args.list:
        for name, spec in scenarios.items():
            print(f"{name:<21} {spec['profile']:<12} {spec['output']}  ({spec['group']})")
        return

    def profile(name):
        settings = {**config["render"], **config["profiles"][args.profile or name]}
        for field in ("size", "font", "bold_font", "foreground", "background", "font_size", "fps", "cell"):
            value = getattr(args, field)
            if value is not None:
                settings[field] = value
        if args.cell is None and (args.font or args.font_size):
            settings.pop("cell", None)
        if args.font and not args.bold_font:
            settings["bold_font"] = args.font
        if settings.get("cell") and (len(settings["cell"]) != 2 or min(settings["cell"]) < 4):
            raise ValueError("cell width and height must both be at least four pixels")
        if not 1 <= settings["fps"] <= 30 or settings["font_size"] < 8:
            raise ValueError("use 1–30 frames per second and a font size of at least 8")
        return settings

    if args.command:
        if args.output is None or args.output.suffix not in (".gif", ".png"):
            parser.error("--command needs --output with a .gif or .png extension")
        capture(args.output, args.command, [json.loads(s) for s in args.step], profile("upright"))
        return
    if not args.aed.is_file():
        parser.error(f"build AED or pass its executable with --aed ({args.aed} is missing)")
    names = [name for name, spec in scenarios.items() if spec["group"] != "development"] if args.all else list(dict.fromkeys(
        name for target in args.assets for name, spec in scenarios.items()
        if target in (name, spec["group"])))
    unknown = set(args.assets) - scenarios.keys() - {spec["group"] for spec in scenarios.values()}
    if unknown or not names:
        parser.error(f"choose assets or groups from --list ({', '.join(sorted(unknown)) or 'none selected'})")

    for name in names:
        spec = scenarios[name]
        if source := spec.get("from"):
            spec = {**scenarios[source], **spec}
        settings = profile(spec["profile"])
        with tempfile.TemporaryDirectory(prefix="aed-record-") as directory:
            capture(args.output_dir / spec["output"],
                    [str(args.aed.resolve()), *spec["args"], *settings.get("args", [])],
                    spec["steps"], settings, Path(directory),
                    spec.get("fixture", False), spec.get("config"), spec.get("crop"))


if __name__ == "__main__":
    try:
        main()
    except (EOFError, KeyError, OSError, ValueError) as error:
        sys.exit(f"record: {error}")
