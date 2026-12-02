#!/usr/bin/env python3
"""Compare instruments under scripted operating rhythms, without an agent.

The demo drains at the working rate from 60% charge. The budget comparison
centres bursts on the single presses they replace and covers whole periods
with the same press count. At a shorter cycle the pauses scale, but the
spacing inside bursts stays fixed to preserve real input timing.
"""

import argparse
import json
import math
import os
import pty
import select
import signal
import sys
import tempfile
import time
from pathlib import Path

import trace

# (period at a 90 s cycle, presses per period, real seconds between presses)
BUDGET = [(5.4, 1, 0), (10.8, 2, 0.45), (16.2, 3, 0.45), (32.4, 6, 0.45)]
BUDGET_SECONDS = 4 * 32.4
RHYTHMS = {
    "pump": [(5.4, 1, 0), (10.8, 2, 0.45), (20, 3, 0.45)],
    "stove": [(30, 1, 0), (60, 2, 0.4), (90, 3, 0.4)],
    "clockwork": [(30, 12, 0.1), (60, 24, 0.1)],
    "flywheel": [(5.4, 1, 0), (12, 3, 0.2), (25, 6, 0.15)],
}


# The pendulum's swing, in seconds, whatever the cycle.
SWING_SECONDS = 2.0


def phase_schedules(seconds, pushes):
    """Two schedules with the same pushes at the same mean rate. One pushes
    at a steady interval that drifts through the swing; the other moves
    each push to the next whole swing after the first push, which sets the
    phase from rest, so every push lands at the same point of the swing."""
    step = seconds / pushes
    drifting = [step / 2 + k * step for k in range(pushes)]
    first = drifting[0]
    locked = [first + SWING_SECONDS * math.ceil((t - first) / SWING_SECONDS - 1e-9)
              for t in drifting]
    return {"drifting": drifting, "locked": locked}


def schedule(rhythm, seconds, cycle):
    period, presses, spacing = rhythm
    period *= cycle / 90
    first = (period - (presses - 1) * spacing) / 2
    if first <= 0:
        raise ValueError("cycle is too short for the fixed spacing inside this burst")
    moments = []
    for group in range(math.ceil(seconds / period)):
        for index in range(presses):
            due = group * period + first + index * spacing
            if due < seconds:
                moments.append(due)
    return moments


def drain(fd, timeout):
    if select.select([fd], [], [], timeout)[0] and not os.read(fd, 65536):
        raise EOFError("demo closed its terminal")


def wait_for_start(log, fd):
    deadline = time.monotonic() + 10
    while time.monotonic() < deadline:
        if log.exists():
            with log.open(encoding="utf-8") as file:
                for line in file:
                    if line.endswith("\n") and json.loads(line)["event"] == "session_start":
                        return time.monotonic()
        drain(fd, 0.02)
    raise TimeoutError("demo did not record its start")


def run(aed, instrument, rhythm, seconds, cycle, budget):
    # A rhythm may carry its own press times.
    moments = rhythm[3] if len(rhythm) > 3 else schedule(rhythm, seconds, cycle)
    sent = 0
    max_lateness = 0
    with tempfile.TemporaryDirectory() as scratch:
        log = Path(scratch, "events.jsonl")
        pid, fd = pty.fork()
        if not pid:
            os.environ.update({"TERM": "xterm-256color", "XDG_CONFIG_HOME": scratch,
                               "XDG_STATE_HOME": scratch})
            try:
                os.execv(aed, [aed, "demo", "--instrument", instrument, "--cycle", str(cycle),
                               "--initial", "60", "--events", str(log)])
            finally:
                os._exit(127)
        reaped = False
        try:
            start = wait_for_start(log, fd)
            for due in [*moments, seconds]:
                while (remaining := start + due - time.monotonic()) > 0:
                    drain(fd, remaining)
                if due < seconds:
                    max_lateness = max(max_lateness, time.monotonic() - start - due)
                    if max_lateness > 0.05:
                        raise RuntimeError(f"input deadline missed by {max_lateness:.3f} s")
                    os.write(fd, b" ")
                    sent += 1
            os.write(fd, b"q")
            deadline = time.monotonic() + 5
            while time.monotonic() < deadline:
                child, status = os.waitpid(pid, os.WNOHANG)
                if child:
                    reaped = True
                    if os.waitstatus_to_exitcode(status) != 0:
                        raise RuntimeError("demo exited unsuccessfully")
                    break
                try:
                    drain(fd, 0.02)
                except (EOFError, OSError):
                    time.sleep(0.02)
            if not reaped:
                raise TimeoutError("demo did not exit")
        finally:
            os.close(fd)
            if not reaped:
                try:
                    os.kill(pid, signal.SIGKILL)
                except ProcessLookupError:
                    pass
                os.waitpid(pid, 0)
        trace.GAPS.clear()
        header, rows = trace.load(str(log))

    summary = trace.summarise(header, rows)
    duration = (rows[-1]["elapsed_ms"] - rows[0]["elapsed_ms"]) / 1000
    if trace.GAPS or rows[0]["event"] != "session_start" or rows[-1]["event"] != "session_end":
        raise RuntimeError("event recording is incomplete")
    if not seconds - 0.05 <= duration <= seconds + 0.15:
        raise RuntimeError(f"timing exceeded tolerance ({duration:.3f} s logged, "
                           f"{max_lateness:.3f} s maximum input lateness)")
    accepted = summary["operations"].get("local", {})
    if budget and instrument in ("pump", "flywheel") and summary["operator_actions"] != sent:
        raise RuntimeError(f"{sent} presses sent, {summary['operator_actions']} accepted")

    weighted = 0
    tiers, efforts = {}, {}
    for t0, t1, row in trace.spans(rows):
        span = t1 - t0
        weighted += span * row["charge_percent"]
        target = row["state"]["target"]
        for shares, key in [(tiers, target["model"]), (efforts, target["effort"])]:
            shares[key] = shares.get(key, 0) + span / duration

    return {
        "instrument": instrument,
        "period_s": rhythm[0] * cycle / 90,
        "presses_per_period": rhythm[1],
        "spacing_s": rhythm[2],
        "cycle_s": cycle,
        "duration_s": duration,
        "presses_sent": sent,
        "accepted": accepted,
        "max_lateness_ms": round(max_lateness * 1000, 1),
        "tier_share": tiers,
        "effort_share": efforts,
        "capability_share": summary["residency_share"]["target"],
        "mean_charge": round(weighted / duration, 1),
        "critical": summary["critical_outcomes"],
        "critical_s": summary["phases"].get("critical", {}).get("seconds", 0),
        "final_tier": rows[-1]["state"]["target"]["model"],
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--seconds", type=float)
    parser.add_argument("--cycle", type=float, default=90)
    parser.add_argument("--aed", type=Path, default=Path("target/release/aed"))
    parser.add_argument("--json", action="store_true", help="print one JSON object per run")
    parser.add_argument("--budget", action="store_true", help="use equal press counts")
    parser.add_argument("--phase", action="store_true",
                        help="pendulum: the same pushes, locked to the swing or drifting through it")
    parser.add_argument("instrument", nargs="*", metavar="INSTRUMENT")
    args = parser.parse_args()
    if not math.isfinite(args.cycle) or args.cycle <= 0:
        parser.error("--cycle must be finite and positive")
    budget_period = BUDGET_SECONDS * args.cycle / 90
    seconds = args.seconds if args.seconds is not None else budget_period if args.budget else 120
    if not math.isfinite(seconds) or seconds <= 0:
        parser.error("--seconds must be finite and positive")
    if args.budget and not math.isclose(seconds / budget_period, round(seconds / budget_period),
                                        rel_tol=0, abs_tol=1e-9):
        parser.error("--budget requires whole periods of every rhythm; omit --seconds for the default")
    if args.phase:
        seconds = args.seconds if args.seconds is not None else 92
        for label, moments in phase_schedules(seconds, 40).items():
            try:
                result = run(str(args.aed.resolve()), "pendulum",
                             (seconds / 40, 1, 0, moments), seconds, args.cycle, False)
            except (OSError, EOFError, ValueError, RuntimeError) as error:
                sys.exit(f"pendulum, {label}: {error}")
            result["schedule"] = label
            if args.json:
                print(json.dumps(result), flush=True)
                continue
            residency = ", ".join(f"{key} {share:.0%}"
                                  for key, share in result["capability_share"].items())
            print(f"pendulum   {label:<9} {result['presses_sent']} pushes  "
                  f"{result['mean_charge']:>5}% mean charge  {residency}  "
                  f"{result['critical']}", flush=True)
        return
    chosen = args.instrument or (["pump", "flywheel"] if args.budget else list(RHYTHMS))
    if any(instrument not in RHYTHMS for instrument in chosen):
        parser.error(f"choose from {', '.join(RHYTHMS)}")

    for instrument in chosen:
        for rhythm in BUDGET if args.budget else RHYTHMS[instrument]:
            try:
                result = run(str(args.aed.resolve()), instrument, rhythm, seconds, args.cycle,
                             args.budget)
            except (OSError, EOFError, ValueError, RuntimeError) as error:
                sys.exit(f"{instrument}, {rhythm[1]} per period: {error}")
            if args.json:
                print(json.dumps(result), flush=True)
                continue
            residency = ", ".join(f"{key} {share:.0%}"
                                  for key, share in result["capability_share"].items())
            print(f"{instrument:<10} {rhythm[1]} per {result['period_s']:>4g} s  "
                  f"{result['mean_charge']:>5}% mean charge  {residency}  "
                  f"{result['presses_sent']} presses sent  {result['critical']}", flush=True)


if __name__ == "__main__":
    main()
