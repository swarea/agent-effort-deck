#!/usr/bin/env python3
"""Summarise an AED event log and draw its trajectory.

usage: trace.py LOG [--json] [--svg OUT.svg]

Each line's state holds until the next line, so every time share below is a
sum of those intervals. AED writes a line when its state changes, at most
once per update loop, so latencies estimate timing at that resolution, and
a `charge` line whenever the charge has moved a point since the last line,
so time-weighted charge is within a point of the deck's. Logs from before
`charge` lines held a stale charge between changes of state and read high
for an instrument that changes state only when worked.
Usage is reported per host and source under the host's own field names and
is never added across them. Standard library only.
"""
import json
import sys
from collections import defaultdict
from html import escape

SCHEMA = 1


# Lines AED reported dropping from the log it was given to summarise.
GAPS = []


def load(path):
    header, rows = None, []
    for number, line in enumerate(open(path, encoding="utf-8"), 1):
        try:
            row = json.loads(line)
        except json.JSONDecodeError:
            sys.exit(f"{path}:{number}: not JSON")
        if row.get("event") == "run":
            if row.get("schema", 0) > SCHEMA:
                sys.exit(f"{path}: schema {row['schema']} is newer than this script reads")
            header = row
        elif row.get("event") == "log_gap":
            # AED dropped lines while the disk was behind and says so here.
            GAPS.append(row.get("dropped_lines", 0))
        else:
            # Logs written before the rename call charge "energy".
            row.setdefault("charge_percent", row.get("energy_percent", 0.0))
            state = row["state"]
            # Early recordings put host state under its own name.
            legacy = state.get(state.get("mode"))
            if "agent" not in state and isinstance(legacy, dict):
                state["agent"] = legacy
            rows.append(row)
    if len(rows) < 2:
        sys.exit(f"{path}: fewer than two state lines")
    return header, rows


def label(capability):
    if not capability:
        return "unknown"
    return f'{capability.get("model", "?")} / {capability.get("effort", "?")}'


def host_state(row):
    agent = row["state"].get("agent") or {}
    state = agent.get("state") or {}
    # Logs written before the rename call the confirmed settings "configured".
    if "configured" in state and "confirmed" not in state:
        state["confirmed"] = state["configured"]
    return state


def spans(rows):
    """(start_s, end_s, row) for each line's interval."""
    for here, after in zip(rows, rows[1:]):
        yield here["elapsed_ms"] / 1000, after["elapsed_ms"] / 1000, here


# Actions closer together than this belong to one burst of operation.
BURST_GAP_S = 2.0


def quantile(values, share):
    if not values:
        return None
    ordered = sorted(values)
    return round(ordered[min(len(ordered) - 1, int(share * len(ordered)))], 2)


def rhythm(rows):
    """When each kind of operator action happened, per pane.

    The log records a state when it changes, so an action is dated by the
    line on which its count rose; several actions within one update loop
    share a time. Intervals and bursts describe timing only, not effort.
    """
    moments = defaultdict(list)
    for before, after in zip(rows, rows[1:]):
        t = after["elapsed_ms"] / 1000
        for pane in ("local", "remote"):
            old = (before["state"].get("operations") or {}).get(pane) or {}
            new = (after["state"].get("operations") or {}).get(pane) or {}
            for kind, n in new.items():
                moments[(pane, kind)] += [t] * max(0, n - old.get(kind, 0))
    result = {}
    every = sorted(t for times in moments.values() for t in times)
    for (pane, kind), times in sorted(moments.items()):
        gaps = [b - a for a, b in zip(times, times[1:])]
        result[f"{pane} {kind}"] = {
            "count": len(times), "median_interval_s": quantile(gaps, 0.5),
            "p90_interval_s": quantile(gaps, 0.9)}
    bursts = []
    for t in every:
        if bursts and t - bursts[-1][1] <= BURST_GAP_S:
            bursts[-1][1] = t
            bursts[-1][2] += 1
        else:
            bursts.append([t, t, 1])
    pauses = [b[0] - a[1] for a, b in zip(bursts, bursts[1:])]
    return result, {
        "bursts": len(bursts),
        "actions_per_burst": round(len(every) / len(bursts), 2) if bursts else None,
        "longest_pause_s": round(max(pauses), 2) if pauses else None,
        "median_pause_s": quantile(pauses, 0.5),
    }


def critical_outcomes(rows):
    """How each critical period ended: recovered on the same model,
    downgraded to the next, or exhausted; open if the log ends first."""
    outcomes = defaultdict(int)
    for index, row in enumerate(rows):
        if row["state"]["phase"] != "critical" or (
                index and rows[index - 1]["state"]["phase"] == "critical"):
            continue
        model = row["state"]["target"]["model"]
        outcome = "open at end"
        for later in rows[index + 1:]:
            phase = later["state"]["phase"]
            if phase == "critical":
                continue
            if phase == "exhausted":
                outcome = "exhausted"
            elif later["state"]["target"]["model"] == model:
                outcome = "recovered"
            else:
                outcome = "downgraded"
            break
        outcomes[outcome] += 1
    return dict(outcomes)


def summarise(header, rows):
    start, end = rows[0]["elapsed_ms"] / 1000, rows[-1]["elapsed_ms"] / 1000
    duration = max(end - start, 1e-9)
    residency = {"target": defaultdict(float), "confirmed": defaultdict(float),
                 "observed": defaultdict(float)}
    phases = defaultdict(lambda: {"seconds": 0.0, "entries": 0, "longest": 0.0})
    mismatch = 0.0
    activity_seconds = defaultdict(float)
    blocked_seconds = defaultdict(float)
    run_phase, run_start = None, start
    for t0, t1, row in spans(rows):
        span = t1 - t0
        residency["target"][label(row["state"]["target"])] += span
        host = host_state(row)
        if host:
            residency["confirmed"][label(host.get("confirmed"))] += span
            residency["observed"][host.get("observed_model") or "unknown"] += span
            mismatch += span if host.get("observed_mismatch") else 0
            activity = host.get("activity") or "unknown"
            activity_seconds[activity] += span
            if activity == "blocked":
                blocked_seconds[(host.get("host_issue") or {}).get("kind", "unknown")] += span
        phase = row["state"]["phase"]
        if phase != run_phase:
            if run_phase in ("critical", "exhausted"):
                phases[run_phase]["longest"] = max(phases[run_phase]["longest"], t0 - run_start)
            if phase in ("critical", "exhausted"):
                phases[phase]["entries"] += 1
            run_phase, run_start = phase, t0
        if phase in ("critical", "exhausted"):
            phases[phase]["seconds"] += span
    if run_phase in ("critical", "exhausted"):
        phases[run_phase]["longest"] = max(phases[run_phase]["longest"], end - run_start)

    # A target change is confirmed when the host reports those settings with
    # nothing pending; a newer target first supersedes it.
    transitions = []
    previous = rows[0]["state"]["target"]
    for index, row in enumerate(rows):
        target = row["state"]["target"]
        if target == previous:
            continue
        t0 = row["elapsed_ms"] / 1000
        outcome, latency = "open at end", None
        for later in rows[index:]:
            host = host_state(later)
            if later["state"]["target"] != target:
                outcome = "superseded"
                break
            if host.get("transition_rejected"):
                outcome = "rejected"
                break
            if host and host.get("confirmed") == target and not host.get("pending"):
                outcome, latency = "confirmed", later["elapsed_ms"] / 1000 - t0
                break
        transitions.append({"at": round(t0, 2), "from": label(previous), "to": label(target),
                            "outcome": outcome, "latency_s": latency and round(latency, 3)})
        previous = target

    # Count a fresh observation for each confirmed model. A lingering model
    # from a previous switch can otherwise look like an immediate observation.
    observed_switches = []
    last_model = (host_state(rows[0]).get("confirmed") or {}).get("model")
    for index, row in enumerate(rows):
        host = host_state(row)
        model = (host.get("confirmed") or {}).get("model")
        if not model or model == last_model:
            continue
        t0 = row["elapsed_ms"] / 1000
        seen = None
        previous_host = host_state(rows[index - 1])
        for later in rows[index:]:
            current = host_state(later)
            if (current.get("confirmed") or {}).get("model") != model:
                break
            count = current.get("observation_count")
            fresh = (count != previous_host.get("observation_count") if count is not None
                     else current.get("observed_model") != previous_host.get("observed_model"))
            if fresh and current.get("observed_model") == model:
                seen = later["elapsed_ms"] / 1000 - t0
                break
            previous_host = current
        observed_switches.append({"at": round(t0, 2), "model": model,
                                  "activity": host.get("activity"),
                                  "latency_s": seen and round(seen, 3)})
        last_model = model

    strokes = rows[-1]["state"].get("strokes", 0) - rows[0]["state"].get("strokes", 0)
    # Actions from a paired controller pane are part of strokes as well.
    remote = rows[-1]["state"].get("remote_strokes", 0) - rows[0]["state"].get("remote_strokes", 0)
    # Each kind of operator action per pane; logs older than this field omit it.
    operations = {}
    for pane in ("local", "remote"):
        last = (rows[-1]["state"].get("operations") or {}).get(pane) or {}
        first = (rows[0]["state"].get("operations") or {}).get(pane) or {}
        counts = {kind: n - first.get(kind, 0) for kind, n in last.items() if n - first.get(kind, 0)}
        if counts:
            operations[pane] = counts
    actions_by_activity = defaultdict(int)
    for before, after in zip(rows, rows[1:]):
        count = after["state"].get("strokes", 0) - before["state"].get("strokes", 0)
        if count > 0:
            activity = host_state(after).get("activity") or after["state"].get("mode", "unknown")
            actions_by_activity[activity] += count
    final = rows[-1]["state"].get("agent") or {}
    usage = {}
    for row in rows:
        total = (row["state"].get("agent") or {}).get("usage_total")
        if total:
            host = row["state"].get("mode", "host")
            usage[f'{host}:{total.get("source", "?")}'] = total
    share = lambda table: {key: round(value / duration, 4)
                           for key, value in sorted(table.items(), key=lambda kv: -kv[1])}
    latencies = sorted(t["latency_s"] for t in transitions if t["latency_s"] is not None)
    return {
        "run": header or {"schema": 0},
        "duration_s": round(duration, 2),
        "operator_actions": strokes,
        "operator_actions_from_controller": remote,
        "operations": operations,
        "log_dropped_lines": sum(GAPS),
        "operation_rhythm": rhythm(rows)[0],
        "operator_bursts": rhythm(rows)[1],
        "critical_outcomes": critical_outcomes(rows),
        "operator_actions_by_activity": dict(actions_by_activity),
        "operator_actions_per_minute": round(strokes / (duration / 60), 2),
        "residency_share": {view: share(table) for view, table in residency.items() if table},
        "observed_mismatch_share": round(mismatch / duration, 4),
        "host_activity_share": share(activity_seconds),
        "host_blocked_seconds": {key: round(value, 3) for key, value in blocked_seconds.items()},
        "phases": {phase: {"seconds": round(v["seconds"], 2), "entries": v["entries"],
                           "longest_s": round(v["longest"], 2)} for phase, v in phases.items()},
        "transitions": transitions,
        "transition_latency_s": {"count": len(latencies),
                                 "median": latencies[len(latencies) // 2] if latencies else None,
                                 "max": latencies[-1] if latencies else None},
        "observed_switches": observed_switches,
        "usage_total_by_source": usage,
        "resource_requests": final.get("resource_request_count"),
        "note": "Shares are of logged time. Latencies estimate timing at the update-loop resolution.",
    }


def svg(header, rows, summary):
    width, left, right = 960, 150, 20
    plot = width - left - right
    start, end = rows[0]["elapsed_ms"] / 1000, rows[-1]["elapsed_ms"] / 1000
    span = max(end - start, 1e-9)
    x = lambda t: left + (t - start) / span * plot
    tiers = (header or {}).get("tiers") or []
    efforts = {tier["model"]: tier["efforts"] for tier in tiers}
    palette = ["#2b8a9e", "#c2763a", "#7a5aa6", "#4f8a3c", "#a8434e", "#5a6f8a"]
    models = []

    def colour(model):
        if model not in models:
            models.append(model)
        return palette[models.index(model) % len(palette)]

    def shade(capability):
        model, effort = capability.get("model"), capability.get("effort")
        levels = efforts.get(model) or [effort]
        rank = levels.index(effort) if effort in levels else 0
        return colour(model), 0.35 + 0.65 * (rank + 1) / len(levels)

    out = []
    lane = lambda y, text: out.append(
        f'<text x="{left - 8}" y="{y}" text-anchor="end" class="l">{escape(text)}</text>')
    # Charge, with critical and exhausted periods shaded behind it.
    top, height = 40, 160
    for t0, t1, row in spans(rows):
        if row["state"]["phase"] in ("critical", "exhausted"):
            out.append(f'<rect x="{x(t0):.1f}" y="{top}" width="{max(x(t1) - x(t0), 0.5):.1f}" '
                       f'height="{height}" fill="#e06666" opacity="0.18"/>')
    # Between lines the deck drains linearly, since a change of drain rate is
    # itself a logged change; while critical or exhausted the charge holds.
    level = lambda charge: top + height - charge / 100 * height
    vertices = []
    for t0, t1, row in spans(rows):
        vertices.append((x(t0), level(row["charge_percent"])))
        if row["state"]["phase"] in ("critical", "exhausted"):
            vertices.append((x(t1), level(row["charge_percent"])))
    vertices.append((x(end), level(rows[-1]["charge_percent"])))
    points = " ".join(f"{px:.1f},{py:.1f}" for px, py in vertices)
    out.append(f'<rect x="{left}" y="{top}" width="{plot}" height="{height}" class="frame"/>')
    out.append(f'<polyline points="{points}" fill="none" stroke="#1f6f80" stroke-width="1.6"/>')
    lane(top + 10, "charge 100%")
    lane(top + height, "0%")
    # Operator actions as ticks.
    y = top + height + 18
    lane(y + 8, "operator actions")
    for before, after in zip(rows, rows[1:]):
        if after["state"].get("strokes", 0) > before["state"].get("strokes", 0):
            out.append(f'<line x1="{x(after["elapsed_ms"] / 1000):.1f}" y1="{y}" '
                       f'x2="{x(after["elapsed_ms"] / 1000):.1f}" y2="{y + 12}" stroke="#333"/>')
    # Capability bands: target, confirmed, observed.
    bands = [("target", lambda row: row["state"]["target"])]
    if any(host_state(row) for row in rows):
        bands += [("confirmed", lambda row: host_state(row).get("confirmed")),
                  ("observed model", lambda row: host_state(row).get("observed_model"))]
    y += 30
    for name, pick in bands:
        lane(y + 12, name)
        for t0, t1, row in spans(rows):
            value = pick(row)
            if not value:
                continue
            if isinstance(value, dict):
                fill, opacity = shade(value)
                tip = label(value)
            else:
                fill, opacity, tip = colour(value), 0.9, value
            hatch = ' stroke="#000" stroke-dasharray="2,2"' if (
                name == "confirmed" and host_state(row).get("pending")) else ""
            out.append(f'<rect x="{x(t0):.1f}" y="{y}" width="{max(x(t1) - x(t0), 0.5):.1f}" '
                       f'height="18" fill="{fill}" opacity="{opacity:.2f}"{hatch}>'
                       f'<title>{escape(tip)} · {t0:.1f}–{t1:.1f}s</title></rect>')
        y += 26
    for switch in summary["observed_switches"]:
        if switch["latency_s"] is not None:
            at = x(switch["at"] + switch["latency_s"])
            out.append(f'<line x1="{at:.1f}" y1="{top}" x2="{at:.1f}" y2="{y - 8}" '
                       f'stroke="#555" stroke-dasharray="3,3"><title>observed '
                       f'{escape(switch["model"])}</title></line>')
    # Time axis.
    for second in range(0, int(span) + 1, max(1, round(span / 10))):
        out.append(f'<text x="{x(start + second):.1f}" y="{y + 10}" text-anchor="middle" class="l">{second}s</text>')
    legend = "  ".join(f"■ {m}" for m in models)
    if header:
        title = (f'AED {header.get("aed_version")} · {header.get("mode")} · '
                 f'{header.get("instrument")} · {header.get("label") or "unlabelled run"}')
    else:
        title = "AED event log without a run header"
    total_height = y + 40
    styles = ("<style>.l{font:11px sans-serif;fill:#333}.t{font:13px sans-serif;fill:#111}"
              ".frame{fill:none;stroke:#bbb}</style>")
    return (f'<svg xmlns="http://www.w3.org/2000/svg" width="{width}" height="{total_height}" '
            f'viewBox="0 0 {width} {total_height}"><title>{escape(title)}</title>{styles}'
            f'<rect width="100%" height="100%" fill="#f7f7f6"/>'
            f'<text x="{left}" y="22" class="t">{escape(title)}</text>'
            + "".join(out) +
            f'<text x="{left}" y="{total_height - 12}" class="l">{escape(legend)}</text></svg>\n')


def main(argv):
    if not argv or argv[0].startswith("-"):
        sys.exit(__doc__)
    header, rows = load(argv[0])
    summary = summarise(header, rows)
    if "--svg" in argv:
        out = argv[argv.index("--svg") + 1]
        with open(out, "w", encoding="utf-8") as file:
            file.write(svg(header, rows, summary))
    if "--json" in argv:
        print(json.dumps(summary, indent=1))
        return
    remote = summary["operator_actions_from_controller"]
    print(f'{summary["duration_s"]} s · {summary["operator_actions"]} operator actions '
          f'({summary["operator_actions_per_minute"]}/min)'
          + (f', {remote} from a controller pane' if remote else ''))
    for pane, counts in summary["operations"].items():
        print(f"  {pane}: " + ", ".join(f"{kind} {n}" for kind, n in sorted(counts.items())))
    if summary["operator_actions_by_activity"]:
        print("  actions: " + ", ".join(f"{activity} {n}" for activity, n in summary["operator_actions_by_activity"].items()))
    for view, table in summary["residency_share"].items():
        print(f"{view:>9}: " + ", ".join(f"{k} {v:.0%}" for k, v in table.items()))
    if summary["host_activity_share"]:
        print("     host: " + ", ".join(f"{k} {v:.0%}" for k, v in summary["host_activity_share"].items()))
    for kind, seconds in summary["host_blocked_seconds"].items():
        print(f"  blocked: {kind} {seconds:g} s")
    for kind, value in summary["operation_rhythm"].items():
        print(f'  {kind}: {value["count"]}, median every {value["median_interval_s"]} s, '
              f'90% within {value["p90_interval_s"]} s')
    bursts = summary["operator_bursts"]
    if bursts["bursts"]:
        print(f'  bursts: {bursts["bursts"]} of {bursts["actions_per_burst"]} actions, '
              f'pauses median {bursts["median_pause_s"]} s, longest {bursts["longest_pause_s"]} s')
    if summary["critical_outcomes"]:
        print("  critical: " + ", ".join(f"{k} {v}" for k, v in summary["critical_outcomes"].items()))
    for phase, value in summary["phases"].items():
        print(f'{phase:>9}: {value["seconds"]} s over {value["entries"]} entries, longest {value["longest_s"]} s')
    latency = summary["transition_latency_s"]
    print(f'transitions: {len(summary["transitions"])}, confirmed {latency["count"]}, '
          f'median {latency["median"]} s, max {latency["max"]} s')
    for switch in summary["observed_switches"]:
        print(f'  confirmed {switch["model"]} at {switch["at"]} s ({switch["activity"]}), '
              f'observed after {switch["latency_s"]} s')
    for source, usage in summary["usage_total_by_source"].items():
        fields = ", ".join(f"{k} {v}" for k, v in usage.items() if k != "source")
        print(f"  usage {source}: {fields}")
    if summary["log_dropped_lines"]:
        print(f'  incomplete log: {summary["log_dropped_lines"]} lines dropped while the disk '
              "was behind; counts and shares above cover only the lines kept")
    print(summary["note"])


if __name__ == "__main__":
    main(sys.argv[1:])
