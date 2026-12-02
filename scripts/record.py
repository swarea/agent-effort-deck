#!/usr/bin/env python3
"""Record a real aed run in a pseudo-terminal as an animated GIF.

usage: record.py OUT.gif COLSxROWS SCRIPT -- AED [ARGS...]

SCRIPT is a comma-separated list of steps:
  wait:SECONDS      let the program run
  key:TEXT          send keys; Python escapes such as \\r and \\x1b work
  tap:N:SECONDS     press Space N times, SECONDS apart
  until:TEXT        run until TEXT is on screen (at most 60 seconds)

Needs the `pyte` and `pillow` Python packages. Every frame is the program's
own terminal output; nothing is drawn by hand.
"""
import fcntl
import os
import pty
import select
import signal
import struct
import sys
import termios
import time

import pyte
from PIL import Image, ImageDraw, ImageFont

FONT = "/usr/share/fonts/truetype/dejavu/DejaVuSansMono.ttf"
CELL_W, CELL_H, MARGIN = 10, 19, 12
BACKGROUND = (16, 23, 27)
FOREGROUND = (229, 237, 239)
NAMED = {
    "black": (0, 0, 0), "red": (240, 120, 110), "green": (130, 200, 130),
    "brown": (230, 200, 120), "yellow": (230, 200, 120), "blue": (110, 150, 230),
    "magenta": (200, 140, 220), "cyan": (90, 210, 215), "white": (229, 237, 239),
}
BLOCKS = "▁▂▃▄▅▆▇█"
FRAME_SECONDS = 0.1


def colour(cell):
    if cell.fg == "default":
        return FOREGROUND
    if cell.fg in NAMED:
        return NAMED[cell.fg]
    try:
        return tuple(int(cell.fg[i:i + 2], 16) for i in (0, 2, 4))
    except ValueError:
        return FOREGROUND


def render(screen, font):
    width = screen.columns * CELL_W + 2 * MARGIN
    height = screen.lines * CELL_H + 2 * MARGIN
    image = Image.new("RGB", (width, height), BACKGROUND)
    draw = ImageDraw.Draw(image)
    for y in range(screen.lines):
        row = screen.buffer[y]
        for x in range(screen.columns):
            cell = row[x]
            if not cell.data.strip():
                continue
            left, top = MARGIN + x * CELL_W, MARGIN + y * CELL_H
            fill = colour(cell)
            if cell.data in BLOCKS:
                # Block elements fill their cell from the bottom, as a terminal draws them.
                rows = round((BLOCKS.index(cell.data) + 1) * CELL_H / 8)
                draw.rectangle([left, top + CELL_H - rows, left + CELL_W - 1,
                                top + CELL_H - 1], fill=fill)
            elif "\u2800" <= cell.data <= "\u28ff":
                # The font has no Braille; draw each raised dot of the cell.
                bits = ord(cell.data) - 0x2800
                for bit, (dx, dy) in enumerate([(0, 0), (0, 1), (0, 2), (1, 0),
                                                (1, 1), (1, 2), (0, 3), (1, 3)]):
                    if bits >> bit & 1:
                        cx, cy = left + 2 + dx * 5, top + 2 + dy * 4.5
                        draw.ellipse([cx, cy, cx + 2, cy + 2], fill=fill)
            elif cell.data == "░":
                for dx in (2, 7):
                    for dy in (3, 9, 15):
                        draw.point((left + dx, top + dy), fill=fill)
            else:
                draw.text((left, top), cell.data, font=font, fill=fill)
    return image


def main():
    if "--" not in sys.argv or len(sys.argv) < 5:
        sys.exit(__doc__)
    out, size, script = sys.argv[1:4]
    command = sys.argv[sys.argv.index("--") + 1:]
    cols, rows = (int(part) for part in size.split("x"))
    screen = pyte.Screen(cols, rows)
    stream = pyte.ByteStream(screen)
    font = ImageFont.truetype(FONT, 16)
    pid, fd = pty.fork()
    if not pid:
        fcntl.ioctl(0, termios.TIOCSWINSZ, struct.pack("HHHH", rows, cols, 0, 0))
        os.environ["TERM"] = "xterm-256color"
        os.execvp(command[0], command)
    frames = []

    def run(seconds, text=None):
        end = time.monotonic() + seconds
        next_frame = time.monotonic()
        while time.monotonic() < end:
            if select.select([fd], [], [], 0.01)[0]:
                try:
                    data = os.read(fd, 65536)
                except OSError:
                    return
                if b"\x1b[c" in data:  # Answer the device-attributes query.
                    os.write(fd, b"\x1b[?62c")
                stream.feed(data)
            if time.monotonic() >= next_frame:
                frames.append(render(screen, font))
                next_frame += FRAME_SECONDS
            if text and any(text in line for line in screen.display):
                return

    run(0.8)
    for step in filter(None, script.split(",")):
        kind, _, value = step.partition(":")
        if kind == "wait":
            run(float(value))
        elif kind == "key":
            os.write(fd, value.encode().decode("unicode_escape").encode("latin-1"))
            run(0.05)
        elif kind == "until":
            run(60, value)
            if not any(value in line for line in screen.display):
                sys.exit(f"{value!r} never appeared")
        elif kind == "tap":
            count, _, gap = value.partition(":")
            for _ in range(int(count)):
                os.write(fd, b" ")
                run(float(gap))
        else:
            sys.exit(f"unknown step {step!r}")
    os.kill(pid, signal.SIGTERM)
    os.waitpid(pid, 0)
    # Drop frames before the program first draws, and merge identical
    # consecutive frames into one longer frame.
    blank = render(pyte.Screen(cols, rows), font).tobytes()
    while frames and frames[0].tobytes() == blank:
        frames.pop(0)
    kept, durations = [], []
    for frame in frames:
        if kept and frame.tobytes() == kept[-1].tobytes():
            durations[-1] += int(FRAME_SECONDS * 1000)
        else:
            kept.append(frame)
            durations.append(int(FRAME_SECONDS * 1000))
    durations[-1] = max(durations[-1], 1500)
    kept[0].save(out, save_all=True, append_images=kept[1:], duration=durations,
                 loop=0, optimize=True)
    print(f"{out}: {len(kept)} frames, {sum(durations) / 1000:.1f}s")


if __name__ == "__main__":
    main()
