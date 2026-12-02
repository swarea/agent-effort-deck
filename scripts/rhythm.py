#!/usr/bin/env python3
"""Compare instruments under scripted operating rhythms, without an agent.

usage: rhythm.py [--seconds S] [--cycle C] [--aed PATH] [--json] [INSTRUMENT ...]

Each run opens the credential-free demo in a pseudo-terminal, presses the
instrument's key on a fixed rhythm, and summarises the event log: actions
and their bursts, the time-weighted mean charge, critical periods and how
they ended, and the model tier at the end. Rhythms are given at the
default 90-second cycle and scaled to --cycle, so a shorter cycle runs the
same comparison faster. The demo drains at the working rate throughout.

The operator here is a script with perfect timing and no feedback: the
results describe the mechanics under these rhythms, not how much attention
or effort a person spends, and a person would react to the display.
"""
import json
import os
import pty
import select
import signal
import sys
import tempfile
import time
from pathlib import Path

sys.path.insert(0, str(Path(__file__).parent))
import trace  # noqa: E402

# (every seconds at a 90 s cycle, presses each time, seconds between presses)
RHYTHMS = {
    "pump": [(5.4, 1, 0), (10.8, 2, 0.25), (20, 3, 0.25)],
    "stove": [(30, 1, 0), (60, 2, 0.4), (90, 3, 0.4)],
    "clockwork": [(30, 12, 0.1), (60, 24, 0.1)],
    "flywheel": [(5.4, 1, 0), (12, 3, 0.2), (25, 6, 0.15)],
}


def run(aed, instrument, rhythm, seconds, cycle):
    every, presses, spacing = rhythm
    every *= cycle / 90
    with tempfile.TemporaryDirectory() as scratch:
        log = Path(scratch, "events.jsonl")
        pid, fd = pty.fork()
        if not pid:
            os.environ.update({"TERM": "xterm-256color", "XDG_CONFIG_HOME": scratch,
                               "XDG_STATE_HOME": scratch})
            os.execv(aed, [aed, "demo", "--instrument", instrument, "--cycle", str(cycle),
                           "--initial", "60", "--events", str(log)])
        start = time.monotonic()
        due = start + 0.5
        try:
            while time.monotonic() - start < seconds:
                now = time.monotonic()
                if now >= due:
                    for n in range(presses):
                        os.write(fd, b" ")
                        if spacing and n + 1 < presses:
                            time.sleep(spacing)
                    due += every
                ready, _, _ = select.select([fd], [], [], max(0.0, min(0.05, due - now)))
                if ready:
                    try:
                        os.read(fd, 65536)
                    except OSError:
                        break
            os.write(fd, b"q")
            deadline = time.monotonic() + 5
            while time.monotonic() < deadline and not os.waitpid(pid, os.WNOHANG)[0]:
                if select.select([fd], [], [], 0.05)[0]:
                    try:
                        os.read(fd, 65536)
                    except OSError:
                        pass
        finally:
            try:
                os.kill(pid, signal.SIGKILL)
                os.waitpid(pid, 0)
            except (ProcessLookupError, ChildProcessError):
                pass
        header, rows = trace.load(str(log))
    summary = trace.summarise(header, rows)
    weighted = sum((t1 - t0) * row["charge_percent"] for t0, t1, row in trace.spans(rows))
    final = rows[-1]["state"]
    return {
        "instrument": instrument,
        "every_s_at_90": rhythm[0],
        "presses": presses,
        "actions": summary["operator_actions"],
        "accepted": {k: v for k, v in summary["operations"].get("local", {}).items()},
        "bursts": summary["operator_bursts"]["bursts"],
        "mean_charge": round(weighted / summary["duration_s"], 1),
        "critical": summary["critical_outcomes"],
        "final_tier": final["target"]["model"],
    }


def main(argv):
    seconds, cycle, aed, chosen, machine = 60.0, 30.0, "target/release/aed", [], False
    args = iter(argv)
    for arg in args:
        if arg == "--seconds":
            seconds = float(next(args))
        elif arg == "--cycle":
            cycle = float(next(args))
        elif arg == "--aed":
            aed = next(args)
        elif arg == "--json":
            machine = True
        elif arg in RHYTHMS:
            chosen.append(arg)
        else:
            sys.exit(__doc__)
    aed = str(Path(aed).resolve())
    print(f"{seconds:g} s per run at a {cycle:g} s cycle "
          f"({seconds * 90 / cycle:g} s of default-cycle time); scripted, not human")
    for instrument in chosen or list(RHYTHMS):
        for rhythm in RHYTHMS[instrument]:
            result = run(aed, instrument, rhythm, seconds, cycle)
            critical = ", ".join(f"{k} {v}" for k, v in result["critical"].items()) or "none"
            accepted = ", ".join(f"{k} {v}" for k, v in sorted(result["accepted"].items()))
            print(f'{instrument:<10} {result["presses"]} every {rhythm[0]:>4g} s: '
                  f'mean charge {result["mean_charge"]:>5}%  critical {critical:<22} '
                  f'ends on {result["final_tier"]:<7} ({accepted})')
            if machine:
                print(json.dumps(result))


if __name__ == "__main__":
    main(sys.argv[1:])
